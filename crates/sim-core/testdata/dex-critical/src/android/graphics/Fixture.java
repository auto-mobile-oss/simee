package android.graphics;
import dalvik.annotation.optimization.*;
public class Fixture {
  @CriticalNative public static native void crit1(int a);
  @CriticalNative public static native long crit2();
  @FastNative public static native void fast();
  public static native void plain();
  public static class Inner {
    @CriticalNative public static native void innerCrit();
  }
}
