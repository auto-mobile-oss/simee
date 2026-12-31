package android.os;

/** What SimeeSensors.java uses of a class that Android has and its SDK leaves out. Compiled against, never shipped. */
public abstract class HwBinder {
    public abstract void onTransact(int code, HwParcel request, HwParcel reply, int flags) throws RemoteException;

    public final void registerService(String name) throws RemoteException {
        throw new UnsupportedOperationException();
    }

    public static void configureRpcThreadpool(long maxThreads, boolean callerWillJoin) {
        throw new UnsupportedOperationException();
    }

    public static void joinRpcThreadpool() {
        throw new UnsupportedOperationException();
    }
}
