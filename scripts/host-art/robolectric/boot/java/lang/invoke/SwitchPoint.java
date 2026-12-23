package java.lang.invoke;

/** The part of SwitchPoint Robolectric uses, which Android's libcore leaves out: a volatile flag tested on every call. */
public class SwitchPoint {
  private static final MethodHandle VALID;

  static {
    try {
      VALID = MethodHandles.Lookup.IMPL_LOOKUP.findVirtual(SwitchPoint.class, "valid", MethodType.methodType(boolean.class));
    } catch (ReflectiveOperationException e) {
      throw new AssertionError(e);
    }
  }

  private volatile boolean invalid;

  private boolean valid() {
    return !invalid;
  }

  public boolean hasBeenInvalidated() {
    return invalid;
  }

  public MethodHandle guardWithTest(MethodHandle target, MethodHandle fallback) {
    return MethodHandles.guardWithTest(VALID.bindTo(this), target, fallback);
  }

  public static void invalidateAll(SwitchPoint[] points) {
    for (SwitchPoint p : points) p.invalid = true;
  }
}
