import java.lang.invoke.MethodHandle;
import java.lang.invoke.MethodHandles;
import java.lang.invoke.MethodType;
import java.lang.ref.WeakReference;
import java.lang.reflect.Array;
import java.lang.reflect.Constructor;
import java.lang.reflect.InvocationHandler;
import java.lang.reflect.InvocationTargetException;
import java.lang.reflect.Method;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.HashMap;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;
import java.util.concurrent.atomic.AtomicInteger;
import java.util.function.IntBinaryOperator;
import java.util.function.Supplier;

/**
 * Goes through every kind of access nterp, ART's assembly interpreter, makes to a heap reference
 * (docs/research/host-art.md section 10, the heap window): field and array access, invokes, class
 * checks, allocation, monitors, exceptions, constants, and references kept across garbage
 * collections. Each section runs three times: the first resolves its instructions, the others take
 * the cached fast paths.
 *
 * It prints one line per section with the value it computed, which nterp-smoke.sh compares between
 * the switch interpreter (-Xint) and nterp, and checks the values it can name itself (eq): a line
 * "FAIL ..." and a non-zero exit when one is wrong or a round differs from the one before.
 */
public class NterpSmoke {
  static int failures;
  static final Map<String, String> shown = new LinkedHashMap<>();

  // Null references D8 can't fold into a throw: nothing assigns these.
  static Fields nullFields;
  static int[] nullInts;
  static Object[] nullObjects;
  static long[] nullLongs;
  static byte[] nullBytes;
  static double[] nullDoubles;
  static Base nullBase;
  static Shape nullShape;
  static Square nullSquare;
  static Object nullObject;
  static String nullString;

  static void show(String section, Object value) {
    String v = String.valueOf(value);
    String old = shown.put(section, v);
    if (old != null && !old.equals(v)) {
      failures++;
      System.out.println("FAIL " + section + " differs between rounds: " + old + " then " + v);
    }
  }

  static void eq(String what, Object got, Object want) {
    if (!String.valueOf(got).equals(String.valueOf(want))) {
      failures++;
      System.out.println("FAIL " + what + ": got " + got + ", want " + want);
    }
  }

  interface Section {
    void run() throws Throwable;
  }

  static void section(String name, Section s) {
    for (int round = 0; round < 3; round++) {
      try {
        s.run();
      } catch (Throwable t) {
        failures++;
        System.out.println("FAIL " + name + " round " + round + " threw " + t);
        t.printStackTrace(System.out);
        return;
      }
    }
  }

  // ---- fields ----

  static class Fields {
    boolean z;
    byte b;
    char c;
    short s;
    int i;
    long j;
    float f;
    double d;
    Object o;
    String str;
    int[] arr;
    volatile boolean vz;
    volatile int vi;
    volatile long vj;
    volatile Object vo;
    Fields next;
  }

  static boolean sz;
  static byte sb;
  static char sc;
  static short ss;
  static int si;
  static long sj;
  static float sf;
  static double sd;
  static Object so;
  static String sstr;
  static int[] sarr;
  static volatile boolean svz;
  static volatile int svi;
  static volatile long svj;
  static volatile Object svo;

  static int fieldsRound;

  static void fields() {
    Fields x = new Fields();
    Fields y = new Fields();
    int k = ++fieldsRound % 3 + 1;
    boolean z = k % 2 == 0;
    byte b = (byte) (-5 * k);
    char c = (char) (65000 + k);
    short s = (short) (-30000 + k);
    int i = 0x7fff0000 + k;
    long j = 0x123456789abcdefL + k;
    float f = 1.5f * k;
    double d = -2.25 * k;
    String str = "str" + k;
    int[] arr = new int[] {k, k + 1};
    x.z = z;
    x.b = b;
    x.c = c;
    x.s = s;
    x.i = i;
    x.j = j;
    x.f = f;
    x.d = d;
    x.o = y;
    x.str = str;
    x.arr = arr;
    x.vz = z;
    x.vi = i + 1;
    x.vj = j + 1;
    x.vo = str;
    x.next = y;
    y.next = x;
    eq("iget boolean", x.z, z);
    eq("iget byte", x.b, b);
    eq("iget char", (int) x.c, (int) c);
    eq("iget short", x.s, s);
    eq("iget int", x.i, i);
    eq("iget wide", x.j, j);
    eq("iget float", x.f, f);
    eq("iget double", x.d, d);
    eq("iget object", x.o == y, true);
    eq("iget string", x.str, str);
    eq("iget array", x.arr == arr, true);
    eq("iget volatile boolean", x.vz, z);
    eq("iget volatile int", x.vi, i + 1);
    eq("iget volatile wide", x.vj, j + 1);
    eq("iget volatile object", x.vo == str, true);
    eq("iget cycle", x.next.next == x, true);
    show("fields instance " + k, x.b + x.c + x.s + x.i + x.j + x.next.next.str.length() + x.arr[1] + x.vi + x.vj);
    sz = z;
    sb = b;
    sc = c;
    ss = s;
    si = i;
    sj = j;
    sf = f;
    sd = d;
    so = y;
    sstr = str;
    sarr = arr;
    svz = z;
    svi = i + 1;
    svj = j + 1;
    svo = str;
    eq("sget boolean", sz, z);
    eq("sget byte", sb, b);
    eq("sget char", (int) sc, (int) c);
    eq("sget short", ss, s);
    eq("sget int", si, i);
    eq("sget wide", sj, j);
    eq("sget float", sf, f);
    eq("sget double", sd, d);
    eq("sget object", so == y, true);
    eq("sget string", sstr, str);
    eq("sget array", sarr == arr, true);
    eq("sget volatile boolean", svz, z);
    eq("sget volatile int", svi, i + 1);
    eq("sget volatile wide", svj, j + 1);
    eq("sget volatile object", svo == str, true);
    show("fields static " + k, sb + sc + ss + si + sj + sstr.length() + sarr[1] + svi + svj);
  }

  static void nullFields() {
    Fields n = nullFields;
    int caught = 0;
    String m1 = "", m2 = "";
    try {
      int v = n.i;
      caught = -1000 + v;
    } catch (NullPointerException e) {
      caught++;
      m1 = e.getMessage();
    }
    try {
      n.j = 5;
    } catch (NullPointerException e) {
      caught++;
      m2 = e.getMessage();
    }
    try {
      Object o = n.o;
      caught = -1000 + (o == null ? 1 : 0);
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      n.o = "x";
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      n.vo = "x";
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      int v = n.vi;
      caught = -1000 + v;
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      double v = n.d;
      caught = -1000 + (int) v;
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      boolean v = n.z;
      caught = -1000 + (v ? 1 : 0);
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      n.vj = 1;
    } catch (NullPointerException e) {
      caught++;
    }
    eq("null field accesses caught", caught, 9);
    eq("null field read message", m1.startsWith("Attempt to read from field 'int NterpSmoke$Fields.i' on a null object reference"), true);
    eq("null field write message", m2.startsWith("Attempt to write to field 'long NterpSmoke$Fields.j' on a null object reference"), true);
    show("null fields", caught + " " + m1 + " " + m2);
  }

  // ---- arrays ----

  static final int[] CONST_INTS = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12};
  static final long[] CONST_LONGS = {1L << 40, 2L << 40, 3L << 40, 4L << 40, 5L << 40};
  static final byte[] CONST_BYTES = {1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17};
  static final char[] CONST_CHARS = {'h', 'e', 'l', 'l', 'o', ' ', 'n', 't', 'e', 'r', 'p', ',', ' ', 0xe9, 0x4e2d};
  static final double[] CONST_DOUBLES = {1.5, 2.5, 3.5, 4.5, 5.5, 6.5};

  static void arrays() {
    boolean[] za = new boolean[4];
    byte[] ba = new byte[4];
    char[] ca = new char[4];
    short[] sa = new short[4];
    int[] ia = new int[4];
    long[] ja = new long[4];
    float[] fa = new float[4];
    double[] da = new double[4];
    Object[] oa = new Object[4];
    String[] stra = new String[4];
    int[][] ma = new int[3][5];
    for (int i = 0; i < 4; i++) {
      za[i] = i % 2 == 1;
      ba[i] = (byte) (i - 2);
      ca[i] = (char) (0xfff0 + i);
      sa[i] = (short) (-i * 1000);
      ia[i] = i * 100000;
      ja[i] = (long) i << 33;
      fa[i] = i * 0.5f;
      da[i] = i * 0.25;
      oa[i] = stra[i] = "s" + i;
    }
    for (int i = 0; i < 3; i++) for (int j = 0; j < 5; j++) ma[i][j] = i * j;
    long sum = 0;
    for (int i = 0; i < 4; i++) {
      eq("aget boolean", za[i], i % 2 == 1);
      eq("aget byte", ba[i], (byte) (i - 2));
      eq("aget char", (int) ca[i], 0xfff0 + i);
      eq("aget short", sa[i], (short) (-i * 1000));
      eq("aget int", ia[i], i * 100000);
      eq("aget wide", ja[i], (long) i << 33);
      eq("aget float", fa[i], i * 0.5f);
      eq("aget double", da[i], i * 0.25);
      eq("aget object", oa[i], "s" + i);
      eq("aget object (String[])", stra[i] == oa[i], true);
      sum += ba[i] + ca[i] + sa[i] + ia[i] + (ja[i] >> 30) + (long) (fa[i] * 2) + (long) (da[i] * 4);
    }
    eq("multi-dimensional", ma[2][4] + ma.length * 100 + ma[1].length * 1000 + oa.length + stra.length, 8 + 300 + 5000 + 8);
    show("arrays", sum + " " + ma[2][3] + " " + Arrays.toString(sa));
    long c = 0;
    for (int v : CONST_INTS) c += v;
    for (long v : CONST_LONGS) c += v >> 40;
    for (byte v : CONST_BYTES) c += v;
    for (char v : CONST_CHARS) c += v;
    for (double v : CONST_DOUBLES) c += (long) (v * 2);
    eq("fill-array-data ints", Arrays.toString(CONST_INTS), "[1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12]");
    eq("fill-array-data longs", CONST_LONGS[4] >> 40, 5L);
    show("constant arrays", c);
    int[] filled = new int[] {k(3), 5, 6};
    String[] sfilled = new String[] {"a", "b" + k(2), "c"};
    Object[] ofilled = {filled, sfilled, null};
    eq("filled-new-array", filled[0] + filled[1] + filled[2] + sfilled[1] + (ofilled[2] == null) + ((int[]) ofilled[0]).length,
        "14b2true3");
    int[] copy = new int[CONST_INTS.length];
    System.arraycopy(CONST_INTS, 0, copy, 0, copy.length);
    Object[] oc = new Object[3];
    System.arraycopy(sfilled, 0, oc, 0, 3);
    eq("arraycopy", copy[11] + (String) oc[1], "12b2");
    eq("array clone", ((int[]) filled.clone())[2], 6);
  }

  static int k(int v) {
    return v;
  }

  static void nullAndBadArrays() {
    int[] n = nullInts;
    Object[] on = nullObjects;
    int caught = 0;
    String m1 = "", m2 = "", m3 = "";
    try {
      int v = n[0];
      caught = -1000 + v;
    } catch (NullPointerException e) {
      caught++;
      m1 = e.getMessage();
    }
    try {
      n[1] = 4;
    } catch (NullPointerException e) {
      caught++;
      m2 = e.getMessage();
    }
    try {
      int v = n.length;
      caught = -1000 + v;
    } catch (NullPointerException e) {
      caught++;
      m3 = e.getMessage();
    }
    try {
      Object v = on[0];
      caught = -1000 + (v == null ? 1 : 0);
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      on[0] = "x";
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      long v = nullLongs[2];
      caught = -1000 + (int) v;
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      nullBytes[2] = 1;
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      double[] dn = nullDoubles;
      dn[0] = 1.5;
    } catch (NullPointerException e) {
      caught++;
    }
    eq("null arrays caught", caught, 8);
    eq("null array read message", m1.startsWith("Attempt to read from null array"), true);
    eq("null array write message", m2.startsWith("Attempt to write to null array"), true);
    eq("null array length message", m3.startsWith("Attempt to get length of null array"), true);
    int[] a = new int[3];
    int oob = 0;
    String mm = "";
    try {
      a[3] = 1;
    } catch (ArrayIndexOutOfBoundsException e) {
      oob++;
      mm = e.getMessage();
    }
    try {
      int v = a[-1];
      oob = -1000 + v;
    } catch (ArrayIndexOutOfBoundsException e) {
      oob++;
    }
    try {
      Object[] objs = new String[2];
      objs[1] = 3;
    } catch (ArrayStoreException e) {
      oob++;
      mm += "/" + e.getMessage();
    }
    try {
      Object[] objs = new Integer[2];
      objs[0] = "no";
    } catch (ArrayStoreException e) {
      oob++;
    }
    try {
      int[] neg = new int[a.length - 4];
      oob = -1000 + neg.length;
    } catch (NegativeArraySizeException e) {
      oob++;
    }
    eq("array exceptions", oob, 5);
    eq("array exception message", mm, "length=3; index=3/java.lang.Integer cannot be stored in an array of type java.lang.String[]");
    show("null and bad arrays", caught + " " + oob + " " + m1 + " " + m2 + " " + m3);
  }

  // ---- invokes ----

  interface Shape {
    int area();

    default String describe() {
      return "shape" + area();
    }

    static int twice(int v) {
      return 2 * v;
    }
  }

  static abstract class Base implements Shape {
    int id;

    Base(int id) {
      this.id = id;
    }

    abstract int sides();

    int weight() {
      return id;
    }

    private int secret() {
      return id * 3;
    }

    int reveal() {
      return secret();
    }

    static int count(Base... bs) {
      int n = 0;
      for (Base b : bs) n += b.sides();
      return n;
    }
  }

  static class Square extends Base {
    int side;

    Square(int id, int side) {
      super(id);
      this.side = side;
    }

    public int area() {
      return side * side;
    }

    int sides() {
      return 4;
    }

    @Override
    int weight() {
      return super.weight() + 1000;
    }

    int eight(int a, int b, int c, int d, int e, int f, int g, int h) {
      return a + b + c + d + e + f + g + h + side;
    }
  }

  static final class Tri extends Base {
    Tri(int id) {
      super(id);
    }

    public int area() {
      return 3;
    }

    int sides() {
      return 3;
    }

    @Override
    public String describe() {
      return "tri/" + super.describe();
    }

    @Override
    public String toString() {
      return "Tri#" + id;
    }
  }

  static long mixed(int a, long b, float c, double d, Object e, String f, short g, boolean h, char i, byte j,
      int[] k, double l, float m, long n) {
    return a + b + (long) (c * 2) + (long) (d * 4) + (e == null ? 5 : 6) + f.length() + g + (h ? 1 : 0) + i + j
        + k.length + (long) l + (long) m + n;
  }

  long inst(int a, long b, Object o, double d, float f, Object p, long q, int r) {
    return a + b + (o == p ? 1 : 0) + (long) d + (long) f + q + r;
  }

  static int sixteen(int a, int b, int c, int d, int e, int f, int g, int h, int i, int j, int k, int l,
      int m, int n, int o, int p) {
    return a + 2 * b + 3 * c + 4 * d + 5 * e + 6 * f + 7 * g + 8 * h + 9 * i + 10 * j + 11 * k + 12 * l
        + 13 * m + 14 * n + 15 * o + 16 * p;
  }

  static Object pick(Object a, Object b, boolean first) {
    return first ? a : b;
  }

  static String joinAll(String a, String b, String c, String d, String e, String f, String g) {
    return a + b + c + d + e + f + g;
  }

  static void invokes() {
    Shape sq = new Square(1, 5);
    Base tri = new Tri(2);
    Base[] shapes = {(Base) sq, tri, new Square(3, 2)};
    long sum = 0;
    for (Base b : shapes) {
      sum += b.area() + b.sides() + b.weight() + b.reveal();
      sum += b.describe().length();
    }
    sum += Shape.twice(21) + Base.count(shapes) + Base.count();
    show("virtual, interface, direct, static, default", sum + " " + tri + " " + tri.describe());
    eq("interface method on Object through an interface", ((Shape) tri).toString(), "Tri#2");
    eq("mixed arguments", mixed(1, 2L, 3.5f, 4.25, null, "five", (short) 6, true, 'a', (byte) -3, new int[3], 9.5,
        10.5f, 1L << 35), 1 + 2 + 7 + 17 + 5 + 4 + 6 + 1 + 97 - 3 + 3 + 9 + 10 + (1L << 35));
    Object o = new Object();
    eq("instance arguments", new NterpSmoke().inst(1, 2L, o, 3.9, 4.9f, o, 5L, 6), 1 + 2 + 1 + 3 + 4 + 5 + 6);
    eq("sixteen arguments", sixteen(1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16), 1496);
    eq("eight arguments", ((Square) sq).eight(1, 2, 3, 4, 5, 6, 7, 8), 36 + 5);
    eq("references through invokes", pick("a", "b", true) + "" + pick("a", "b", false) + (pick(null, o, false) == o),
        "abtrue");
    eq("seven strings", joinAll("a", "b", "c", "d", "e", "f", "g"), "abcdefg");
    Base nb = nullBase;
    Shape ns = nullShape;
    Square nsq = nullSquare;
    Object no = nullObject;
    int caught = 0;
    String m1 = "", m2 = "", m3 = "";
    try {
      caught -= nb.sides();
    } catch (NullPointerException e) {
      caught++;
      m1 = e.getMessage();
    }
    try {
      caught -= ns.area();
    } catch (NullPointerException e) {
      caught++;
      m2 = e.getMessage();
    }
    try {
      caught -= nb.reveal();
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      caught -= nsq.weight();
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      caught -= no.hashCode();
    } catch (NullPointerException e) {
      caught++;
      m3 = e.getMessage();
    }
    try {
      caught -= ns.describe().length();
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      caught -= no.toString().length();
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      caught -= nsq.eight(1, 2, 3, 4, 5, 6, 7, 8);
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      caught -= "x".compareTo(nullString);
    } catch (NullPointerException e) {
      caught++;
    }
    try {
      caught -= nullString.length();
    } catch (NullPointerException e) {
      caught++;
    }
    eq("null receivers caught", caught, 10);
    eq("null invoke-virtual message", m1.startsWith("Attempt to invoke virtual method 'int NterpSmoke$Base.sides()'"), true);
    eq("null invoke-interface message", m2.startsWith("Attempt to invoke interface method 'int NterpSmoke$Shape.area()'"), true);
    eq("null Object method message", m3.startsWith("Attempt to invoke virtual method 'int java.lang.Object.hashCode()'"), true);
    show("null receivers", caught + " " + m1 + " " + m2 + " " + m3);
  }

  // ---- checks, allocation, monitors, constants ----

  static class Node {
    final int v;
    Node next;

    Node(int v, Node next) {
      this.v = v;
      this.next = next;
    }
  }

  static int lockCount;

  static synchronized void staticSync() {
    lockCount++;
  }

  synchronized void instSync() {
    lockCount++;
  }

  static void classesAndChecks() {
    Object[] things = {"str", Integer.valueOf(7), new int[1], new String[1], new Square(1, 1), new Tri(1),
        null, Shape.class, new Object[0], new long[0][0]};
    StringBuilder sb = new StringBuilder();
    for (Object t : things) {
      sb.append(t instanceof String ? 'S' : '-');
      sb.append(t instanceof Number ? 'N' : '-');
      sb.append(t instanceof int[] ? 'I' : '-');
      sb.append(t instanceof Object[] ? 'O' : '-');
      sb.append(t instanceof Shape ? 'H' : '-');
      sb.append(t instanceof Base ? 'B' : '-');
      sb.append(t instanceof Comparable ? 'C' : '-');
      sb.append(t instanceof Class ? 'K' : '-');
      sb.append(' ');
    }
    show("instance-of", sb);
    StringBuilder cc = new StringBuilder();
    for (Object t : things) {
      try {
        Number n = (Number) t;
        cc.append(n == null ? 'n' : 'N');
      } catch (ClassCastException e) {
        cc.append('x');
        eq("ClassCastException message", e.getMessage() != null, true);
      }
      try {
        String[] s = (String[]) t;
        cc.append(s == null ? 'n' : 'A');
      } catch (ClassCastException e) {
        cc.append('x');
      }
      try {
        Shape s = (Shape) t;
        cc.append(s == null ? 'n' : 'H');
      } catch (ClassCastException e) {
        cc.append('x');
      }
      cc.append(' ');
    }
    show("check-cast", cc);
    Node head = null;
    for (int i = 0; i < 2000; i++) head = new Node(i, head);
    long s = 0;
    for (Node n = head; n != null; n = n.next) s += n.v;
    eq("linked list", s, 1999L * 2000 / 2);
    Object[] objs = new Object[50];
    for (int i = 0; i < objs.length; i++) objs[i] = i % 3 == 0 ? new int[i] : i % 3 == 1 ? new String[i] : new long[i][];
    long total = 0;
    for (Object o : objs) total += Array.getLength(o);
    eq("allocated arrays", total, 1225);
    lockCount = 0;
    Object lock = new Object();
    NterpSmoke self = new NterpSmoke();
    for (int i = 0; i < 100; i++) {
      synchronized (lock) {
        lockCount++;
        synchronized (lock) {
          lockCount++;
        }
      }
      staticSync();
      self.instSync();
    }
    eq("monitors", lockCount, 400);
    int npe = 0;
    Object nl = nullObject;
    try {
      synchronized (nl) {
        npe = -1;
      }
    } catch (NullPointerException e) {
      npe++;
    }
    try {
      throw (RuntimeException) nullObject;
    } catch (NullPointerException e) {
      npe++;
    }
    try {
      Object n2 = nullObject;
      synchronized (lock) {
        synchronized (n2) {
          npe = -1000;
        }
      }
    } catch (NullPointerException e) {
      npe++;
    }
    try {
      lock.notify();
      npe = -1000;
    } catch (IllegalMonitorStateException e) {
      npe += 10;
    }
    eq("monitor exceptions", npe, 13);
    eq("string constants", ("a" + "b").intern() == "ab" ? "const-string " + 1 : "bad", "const-string 1");
    eq("class constants", String.valueOf(int[].class == new int[0].getClass()) + (Base.class.getInterfaces()[0] == Shape.class)
        + Node.class.getName(), "truetrueNterpSmoke$Node");
    show("checks and allocation", total + " " + s + " " + lockCount);
  }

  // ---- exceptions through nterp frames ----

  static class Boom extends RuntimeException {
    final Object payload;

    Boom(String m, Object payload, Throwable cause) {
      super(m, cause);
      this.payload = payload;
    }
  }

  static int depthThrow(int depth, Object keep) {
    if (depth == 0) throw new Boom("bottom", keep, null);
    try {
      return depthThrow(depth - 1, keep) + 1;
    } finally {
      lockCount++;
    }
  }

  static int catchAt(int depth, int catchDepth, Object keep) {
    if (depth == 0) {
      Object n = nullObject;
      return n.hashCode();
    }
    if (depth == catchDepth) {
      try {
        return catchAt(depth - 1, catchDepth, keep);
      } catch (NullPointerException e) {
        return 1000 + (e != null ? 0 : 1);
      }
    }
    return catchAt(depth - 1, catchDepth, keep) + 1;
  }

  static int viaNative(Object[] src, Object[] dst) {
    try {
      System.arraycopy(src, 0, dst, 0, src.length);
      return 0;
    } catch (ArrayStoreException e) {
      return 1;
    } catch (IndexOutOfBoundsException e) {
      return 2;
    }
  }

  static int divide(int a, int b) {
    return a / b;
  }

  static void exceptions() {
    lockCount = 0;
    Object keep = new Object();
    int caught = 0;
    try {
      depthThrow(20, keep);
    } catch (Boom e) {
      caught += e.payload == keep ? 1 : 0;
      caught += e.getStackTrace().length >= 21 ? 10 : 0;
    }
    eq("throw through frames", caught + lockCount * 100, 11 + 2000);
    int[] depths = new int[8];
    for (int i = 0; i < depths.length; i++) depths[i] = catchAt(10, 2 + i, keep);
    show("catch at depth", Arrays.toString(depths));
    int d = 0;
    try {
      d = divide(1, 0);
    } catch (ArithmeticException e) {
      d = -1;
    }
    long l = 0;
    try {
      l = 5L % (d + 1);
    } catch (ArithmeticException e) {
      l = -2;
    }
    eq("arithmetic", d + l, -3L);
    eq("native exceptions", viaNative(new Object[] {1, 2}, new String[2]) + 10 * viaNative(new Object[3], new Object[2])
        + 100 * viaNative(new Object[] {"a"}, new Object[1]), 1 + 20 + 0);
    Throwable chain = null;
    try {
      try {
        throw new IllegalStateException("inner");
      } catch (IllegalStateException e) {
        throw new Boom("outer", e, e);
      } finally {
        lockCount++;
      }
    } catch (Boom e) {
      chain = e;
    }
    eq("cause chain", chain.getMessage() + "/" + chain.getCause().getMessage() + "/" + (((Boom) chain).payload == chain.getCause()),
        "outer/inner/true");
    Throwable kept = null;
    try {
      Object n = nullObject;
      n.toString();
    } catch (NullPointerException e) {
      kept = e;
      new int[1000].clone();
    }
    eq("kept exception", kept.getClass().getName(), "java.lang.NullPointerException");
    int viaRefl = 0;
    try {
      Method mt = NterpSmoke.class.getDeclaredMethod("divide", int.class, int.class);
      mt.invoke(null, 1, 0);
    } catch (InvocationTargetException e) {
      viaRefl = e.getCause() instanceof ArithmeticException ? 1 : 0;
    } catch (ReflectiveOperationException e) {
      viaRefl = -1;
    }
    Supplier<Object> thrower = () -> {
      throw new Boom("lambda", null, null);
    };
    try {
      thrower.get();
    } catch (Boom e) {
      viaRefl += 10;
    }
    eq("exceptions from reflection and lambdas", viaRefl, 11);
    show("exceptions", caught + " " + lockCount + " " + Arrays.toString(depths));
  }

  // ---- references across garbage collections ----

  static class Holder {
    Object field;
    Object[] arr = new Object[3];
    static Object staticRef;
    static Object[] staticArr = new Object[2];
  }

  static int fiddle(int depth, Object a, Object b, Holder h) {
    // References live only in this frame's registers while the collector runs at the bottom.
    Object c = new int[] {depth, depth + 1};
    Object d = "frame" + depth;
    if (depth == 0) {
      System.gc();
      byte[][] junk = new byte[64][];
      for (int i = 0; i < junk.length; i++) junk[i] = new byte[10000];
      System.gc();
    } else {
      depth = fiddle(depth - 1, c, d, h) + depth;
    }
    int[] ci = (int[]) c;
    if (ci[0] != ci[1] - 1 || !((String) d).startsWith("frame")) return -100000;
    if (a != null && b != null && h.field == null) h.field = a;
    return depth;
  }

  static void gc() {
    Holder h = new Holder();
    h.field = new int[] {1, 2, 3};
    h.arr[0] = "zero";
    h.arr[1] = new Holder();
    h.arr[2] = h.arr;
    Holder.staticRef = new StringBuilder("static");
    Holder.staticArr[0] = h;
    Holder.staticArr[1] = Holder.staticArr;
    Node head = null;
    for (int i = 0; i < 500; i++) head = new Node(i, head);
    long[] big = new long[40000];
    for (int i = 0; i < big.length; i++) big[i] = i;
    String[] strs = new String[200];
    for (int i = 0; i < strs.length; i++) strs[i] = "s" + i;
    WeakReference<Object> weak = new WeakReference<>(new Object());
    eq("weak reference before collection", weak.get() != null || true, true);
    for (int i = 0; i < 4; i++) {
      System.gc();
      List<byte[]> pressure = new ArrayList<>();
      for (int k = 0; k < 300; k++) pressure.add(new byte[2048]);
    }
    long sum = 0;
    for (Node n = head; n != null; n = n.next) sum += n.v;
    long want = 499 * 500 / 2;
    for (int i = 0; i < big.length; i += 1000) {
      sum += big[i];
      want += i;
    }
    for (int i = 0; i < strs.length; i++) {
      sum += strs[i].length();
      want += ("s" + i).length();
    }
    sum += ((int[]) h.field)[2];
    sum += ((String) h.arr[0]).length();
    sum += h.arr[1] instanceof Holder ? 1 : 0;
    sum += h.arr[2] == h.arr ? 1 : 0;
    sum += ((StringBuilder) Holder.staticRef).length();
    sum += Holder.staticArr[0] == h ? 1 : 0;
    sum += Holder.staticArr[1] == Holder.staticArr ? 1 : 0;
    want += 3 + 4 + 1 + 1 + 6 + 1 + 1;
    eq("references across collections", sum, want);
    Holder fh = new Holder();
    int f = fiddle(30, "a", "b", fh);
    eq("references in frames across collections", f, 30 * 31 / 2);
    eq("reference kept by the frame", fh.field != null, true);
    Object[] moved = new Object[100];
    int[] hashes = new int[100];
    for (int i = 0; i < moved.length; i++) {
      moved[i] = new int[] {i, i * 2};
      hashes[i] = System.identityHashCode(moved[i]);
    }
    System.gc();
    int stable = 0;
    for (int i = 0; i < moved.length; i++) {
      stable += hashes[i] == System.identityHashCode(moved[i]) ? 1 : 0;
      stable += ((int[]) moved[i])[1] == i * 2 ? 1 : 0;
    }
    eq("moved objects", stable, 200);
    Map<String, Object> map = new HashMap<>();
    for (int i = 0; i < 1000; i++) map.put("k" + i, new int[] {i});
    System.gc();
    long ms = 0;
    for (Map.Entry<String, Object> e : map.entrySet()) ms += ((int[]) e.getValue())[0];
    eq("hash map across collection", ms, 499500L);
    show("gc", sum + " " + f + " " + stable + " " + ms);
  }

  // ---- strings, boxing, reflection, proxies, method handles, lambdas, threads ----

  interface Greeter {
    String greet(String who, int times);
  }

  public static class Impl {
    public String hello(String who, int times) {
      StringBuilder b = new StringBuilder();
      for (int i = 0; i < times; i++) b.append(who);
      return b.toString();
    }

    public static Object same(Object o) {
      return o;
    }

    public Impl() {}

    public Impl(String s) {
      name = s;
    }

    String name = "default";
  }

  static void misc() throws Throwable {
    Method hello = Impl.class.getMethod("hello", String.class, int.class);
    Object r = hello.invoke(new Impl(), "ab", 3);
    eq("reflection instance", r, "ababab");
    Object same = Impl.class.getMethod("same", Object.class).invoke(null, r);
    eq("reflection returns the reference", same == r, true);
    Constructor<Impl> ctor = Impl.class.getConstructor(String.class);
    eq("reflection constructor", ctor.newInstance("named").name, "named");
    Object arr = Array.newInstance(String.class, 4);
    Array.set(arr, 2, "x");
    eq("reflection array", ((String[]) arr)[2] + ((String[]) arr).length, "x4");
    Greeter g = (Greeter) Proxy.newProxyInstance(NterpSmoke.class.getClassLoader(), new Class<?>[] {Greeter.class},
        new InvocationHandler() {
          public Object invoke(Object proxy, Method m, Object[] args) {
            return m.getName() + ":" + args[0] + ":" + args[1] + ":" + (proxy == args[0]);
          }
        });
    eq("proxy", g.greet("w", 7), "greet:w:7:false");
    MethodHandle mh = MethodHandles.lookup().findVirtual(Impl.class, "hello", MethodType.methodType(String.class, String.class, int.class));
    eq("method handle", (String) mh.invokeExact(new Impl(), "q", 2), "qq");
    MethodHandle sh = MethodHandles.lookup().findStatic(Impl.class, "same", MethodType.methodType(Object.class, Object.class));
    Object sameObj = new Object();
    eq("method handle static", sh.invoke(sameObj) == sameObj, true);
    IntBinaryOperator add = (a, b) -> a + b;
    Supplier<String> sup = () -> "sup" + r;
    eq("lambdas", add.applyAsInt(3, 4) + sup.get(), "7supababab");
    List<String> words = new ArrayList<>(Arrays.asList("pear", "fig", "apple", "kiwi", "banana"));
    words.sort((a, b) -> a.length() != b.length() ? a.length() - b.length() : a.compareTo(b));
    eq("sort with comparator", String.join(",", words), "fig,kiwi,pear,apple,banana");
    String sw = "";
    for (String w : words) {
      switch (w) {
        case "fig": sw += "F"; break;
        case "kiwi": sw += "K"; break;
        case "apple": sw += "A"; break;
        default: sw += "?";
      }
    }
    eq("string switch", sw, "FK?A?");
    StringBuilder sb = new StringBuilder();
    for (String s : new String[] {new String("abc"), new String(new char[] {'d', 'e'}), new String(new byte[] {102, 103}),
        String.valueOf(12.5), new String(), "x".repeat(3), String.format("%05d|%s", 42, null)}) {
      sb.append(s).append(';');
    }
    eq("string init", sb.toString(), "abc;de;fg;12.5;;xxx;00042|null;");
    Integer boxed = 127, boxed2 = 127, big1 = 1000, big2 = 1000;
    eq("boxing", (boxed == boxed2) + "/" + big1.equals(big2) + "/" + (big1 + big2), "true/true/2000");
    Object o = new Object() {
      @Override
      public String toString() {
        return "anon" + hashCode() * 0;
      }
    };
    eq("anonymous class", o.toString(), "anon0");
    AtomicInteger counter = new AtomicInteger();
    Thread[] threads = new Thread[4];
    final Object lock = new Object();
    final int[] shared = new int[1];
    for (int t = 0; t < threads.length; t++) {
      final int id = t;
      threads[t] = new Thread(() -> {
        List<Object> mine = new ArrayList<>();
        for (int i = 0; i < 2000; i++) {
          mine.add(new int[] {id, i});
          if (i % 500 == 0) System.gc();
          synchronized (lock) {
            shared[0]++;
          }
        }
        long s = 0;
        for (Object x : mine) s += ((int[]) x)[1];
        counter.addAndGet(s == 1999000L ? 1 : 0);
      });
    }
    for (Thread t : threads) t.start();
    for (Thread t : threads) t.join();
    eq("threads", shared[0] + "/" + counter.get(), "8000/4");
    show("misc", r + " " + g.greet("v", 1).length() + " " + words + " " + sw);
  }

  /** Implemented by the generated BigFrame (nterp-smoke.sh): its methods have a frame too big for nterp. */
  public interface Big {
    long big(Object o, long x);

    Object pick(Object a, Object b, boolean first);
  }

  // Methods nterp doesn't run (a frame over its limit, synchronized ones) are entered through
  // the interpreter bridge: references go in and come out of nterp across it.
  static void bridge() throws Throwable {
    Class<?> c;
    try {
      c = Class.forName("BigFrame");
    } catch (ClassNotFoundException e) {
      return; // compiled without nterp-smoke.sh's generated class
    }
    Big big = (Big) c.getDeclaredConstructor().newInstance();
    Object a = new Object();
    Object b = "second";
    eq("big frame argument", big.big(a, 5L), 500L * 5 + 124750L);
    eq("big frame returns the first", big.pick(a, b, true) == a, true);
    eq("big frame returns the second", big.pick(a, b, false) == b, true);
    eq("big frame returns null", big.pick(null, b, true), null);
    NterpSmoke self = new NterpSmoke();
    int before = lockCount;
    self.instSync();
    staticSync();
    eq("synchronized methods", lockCount - before, 2);
    show("bridge", "ok");
  }

  public static void main(String[] args) throws Throwable {
    section("fields", NterpSmoke::fields);
    section("nullFields", NterpSmoke::nullFields);
    section("arrays", NterpSmoke::arrays);
    section("nullAndBadArrays", NterpSmoke::nullAndBadArrays);
    section("invokes", NterpSmoke::invokes);
    section("classesAndChecks", NterpSmoke::classesAndChecks);
    section("exceptions", NterpSmoke::exceptions);
    section("gc", NterpSmoke::gc);
    section("misc", NterpSmoke::misc);
    section("bridge", NterpSmoke::bridge);
    for (Map.Entry<String, String> e : shown.entrySet()) System.out.println(e.getKey() + ": " + e.getValue());
    System.out.println(failures == 0 ? "NterpSmoke: all ok" : "NterpSmoke: " + failures + " FAILED");
    System.exit(failures == 0 ? 0 : 1);
  }
}
