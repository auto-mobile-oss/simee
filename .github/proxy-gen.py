# Writes ProxyRace.java. Interfaces of 200 methods each, whose code items start with a known (registers, ins):
#   two:   default void m(Object a) {}                    registers 2, ins 2 -> 0x00020002
#   three: default void m(Object a, Object b) {}          registers 3, ins 3 -> 0x00030003
#   long4: default void m(long a, Object b) {}            registers 4, ins 4 -> 0x00040004
#   more:  default int m(int a) { locals }                registers above ins, so the halves differ
#   none:  void m(Object a);                              no code: data_ is null
import sys
N=200
def iface(name, body): return 'interface %s {\n%s\n}\n' % (name, '\n'.join('  '+body.replace('#',str(i)) for i in range(N)))
src='''import java.lang.reflect.InvocationHandler;
import java.lang.reflect.Proxy;
'''
src+=iface('Two','default void m#(Object a) {}')
src+=iface('Three','default void m#(Object a, Object b) {}')
src+=iface('Long4','default void m#(long a, Object b) {}')
src+=iface('More','default long m#(int a, int b) { long x = (long) a * b; long y = x ^ (x >>> 7); long z = y * x + a; return z ^ (y << 3) ^ x; }')
src+=iface('None','void m#(Object a);')
src+='''
public class ProxyRace {
  static volatile Object sink;
  static volatile long made;
  static final class Loader extends ClassLoader { Loader(ClassLoader p) { super(p); } }
  public static void main(String[] args) throws Exception {
    Class<?> of = Class.forName(args[0]);
    int makers = Integer.parseInt(args[1]);
    long began = System.nanoTime();
    long until = began + Long.parseLong(args[2]) * 1000000000L;
    final InvocationHandler h = (p, m, a) -> null;
    final long[] counts = new long[makers];
    Thread[] ts = new Thread[makers];
    for (int i = 0; i < makers; i++) {
      final int me = i;
      ts[i] = new Thread(() -> {
        while (System.nanoTime() < until) {
          sink = Proxy.newProxyInstance(new Loader(ProxyRace.class.getClassLoader()), new Class<?>[] {of}, h);
          counts[me]++;
        }
      });
      ts[i].start();
    }
    long gcs = 0, said = began;
    while (System.nanoTime() < until) {
      Runtime.getRuntime().gc();
      gcs++;
      // A run that crashes has said how far it was.
      if (System.nanoTime() - said >= 1000000000L) { said = System.nanoTime(); say("AT ", args[0], began, counts, gcs); }
    }
    for (Thread t : ts) t.join();
    say("DONE ", args[0], began, counts, gcs);
  }
  static void say(String what, String of, long began, long[] counts, long gcs) {
    long n = 0;
    for (long c : counts) n += c;
    System.out.println(what + of + " ms=" + (System.nanoTime() - began) / 1000000 + " proxies=" + n + " gcs=" + gcs);
    System.out.flush();
  }
}
'''
open(sys.argv[1],'w').write(src)
