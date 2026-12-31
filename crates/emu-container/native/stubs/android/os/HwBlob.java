package android.os;

/** As HwBinder.java here. */
public class HwBlob {
    public HwBlob(int size) {}

    public final native void putBool(long offset, boolean x);

    public final native void putInt8(long offset, byte x);

    public final native void putInt32(long offset, int x);

    public final native void putInt64(long offset, long x);

    public final native void putFloat(long offset, float x);

    public final native void putString(long offset, String x);

    public final native void putBlob(long offset, HwBlob blob);
}
