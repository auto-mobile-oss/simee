package android.os;

import java.util.ArrayList;

/** As HwBinder.java here. */
public class HwParcel {
    public static final int STATUS_SUCCESS = 0;

    public final native void enforceInterface(String name);

    public final native void writeStatus(int status);

    public final native void send();

    public final native void writeInt32(int x);

    public final native void writeString(String x);

    public final native void writeStringVector(ArrayList<String> x);

    public final native void writeBuffer(HwBlob blob);

    public final native boolean readBool();

    public final native int readInt32();

    public final native long readInt64();
}
