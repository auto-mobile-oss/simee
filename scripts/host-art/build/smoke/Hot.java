/** Loops hot enough to be compiled, over what compiled code does with references. Prints one number. */
public class Hot {
  interface Shape {
    int area();
  }

  record Square(int side) implements Shape {
    public int area() {
      return side * side;
    }
  }

  static class Box implements Shape {
    Shape inner;
    volatile Shape latest;
    static Shape last;

    Box(Shape inner) {
      this.inner = inner;
    }

    Shape inner() {  // Small enough that ART uses a function of its own instead of compiling it.
      return inner;
    }

    public int area() {
      return inner().area() + 1;
    }
  }

  static int fault(Object[] from, int i) {
    try {
      switch (i % 4) {
        case 0: return ((Box) from[i % from.length]).inner.area();
        case 1: return from[from.length + i].hashCode();
        case 2: return ((Box) null).inner.area();
        default: throw new IllegalStateException();
      }
    } catch (ClassCastException e) {
      return 1;
    } catch (ArrayIndexOutOfBoundsException | NullPointerException e) {
      return 2;
    } catch (RuntimeException e) {
      return 3;
    }
  }

  static long round(int n, String[] words) {
    long sum = 0;
    Object[] kept = new Object[64];
    for (int i = 0; i < n; i++) {
      Shape s = i % 3 == 0 ? new Square(i % 100) : new Box(new Square(i % 50));
      kept[i % kept.length] = s;
      if (kept[(i * 7) % kept.length] instanceof Box b) {
        b.latest = s;
        Box.last = b;
        sum += b.area() + b.latest.area();
      }
      synchronized (s) {
        sum = sum * 31 + s.area() + fault(kept, i);
      }
      String word = words[i % words.length];
      sum += word.compareTo(words[(i + 1) % words.length]) + word.charAt(i % word.length()) + word.indexOf('r');
    }
    return sum;
  }

  public static void main(String[] a) throws Exception {
    Thread collector = new Thread(() -> {
      while (true) System.gc();
    });
    collector.setDaemon(true);
    collector.start();
    String[] words = {"square", "box", "réservoir", "" + System.class.getName()};
    long sum = 0;
    for (int i = 0; i < 40; i++) sum = sum * 17 + round(2000, words);
    System.out.println("hot " + sum);
  }
}
