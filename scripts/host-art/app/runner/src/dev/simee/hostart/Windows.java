package dev.simee.hostart;

import android.graphics.Rect;
import android.os.IBinder;
import android.view.IWindow;
import android.view.WindowManager;
import android.view.WindowRelayoutResult;

/** The window manager's session: what ViewRootImpl asks to add, size and draw a window. */
final class Windows {
  private Windows() {}

  private static Fakes.Service session;

  static synchronized Fakes.Service session() {
    if (session != null) return session;
    Fakes.Service s = Fakes.service("window_session", "android.view.IWindowSession");
    s.answer("addToDisplayAsUser", args -> {
      WindowManager.LayoutParams lp = (WindowManager.LayoutParams) args[1];
      Log.i("window added: " + lp.getTitle() + " type=" + lp.type);
      return 0;
    });
    s.answer("relayout", args -> {
      WindowRelayoutResult r = (WindowRelayoutResult) args[8];
      Device d = Services.device;
      Rect full = new Rect(0, 0, d.width, d.height);
      r.frames.frame.set(full);
      r.frames.displayFrame.set(full);
      r.frames.parentFrame.set(full);
      r.frames.compatScale = 1f;
      r.frames.seq = (Integer) args[6];
      r.mergedConfiguration.setConfiguration(d.configuration(), d.configuration());
      Reflect.set(r.surfaceControl, "mNativeObject", 1L);
      return 0;
    });
    s.ignore("remove", "setInsets", "finishDrawing", "pokeDrawLock", "updateRequestedVisibleTypes",
        "updateAnimatingTypes", "setOnBackInvokedCallbackInfo", "reportKeepClearAreasChanged",
        "reportSystemGestureExclusionChanged", "notifyImeWindowVisibilityChangedFromClient",
        "clearTouchableRegion");
    session = s;
    return s;
  }
}
