package dev.simee.hostart;

/**
 * The Java side of libsimee_host's special natives (native/special.c): what the window system
 * would answer, answered by the runner's own virtual display.
 */
public final class Natives {
  private Natives() {}

  // android.view.DisplayEventReceiver
  public static long vsyncInit(Object receiverRef) {
    return Vsync.register(receiverRef);
  }

  public static void vsyncSchedule(long id) {
    Vsync.schedule(id);
  }

  public static Object vsyncData(long id) {
    return Vsync.latestData(id);
  }

  // android.graphics.BLASTBufferQueue
  public static long blastCreate(String name) {
    return Surfaces.create(name);
  }

  public static Object blastSurface(long ptr) {
    return Surfaces.surface(ptr);
  }

  public static void blastUpdate(long ptr, int w, int h) {
    Surfaces.update(ptr, w, h);
  }
}
