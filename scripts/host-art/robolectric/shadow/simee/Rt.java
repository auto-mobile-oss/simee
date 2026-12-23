package simee;

/** Runtime.version(), which Android 15's libcore lacks: prep.py points its callers here. */
public final class Rt {
  public static final class Version {
    public int feature() {
      return 21;
    }

    public java.util.List<Integer> version() {
      return java.util.Arrays.asList(21);
    }
  }

  public static Version version() {
    return new Version();
  }

  public static void main(String[] a) {}

  public static Runtime getRuntime() {
    return Runtime.getRuntime();
  }
}
