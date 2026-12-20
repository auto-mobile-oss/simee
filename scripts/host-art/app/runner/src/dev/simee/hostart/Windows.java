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
      // What the window manager tells a window once it has put it on screen: the app is visible and
      // the window has focus (touch mode, as on a phone with no keyboard).
      IWindow window = (IWindow) args[0];
      Main.later(0, () -> {
        try {
          window.dispatchAppVisibility(true);
          Object vri = Reflect.get(window, "mViewAncestor");
          if (vri instanceof java.lang.ref.WeakReference) vri = ((java.lang.ref.WeakReference<?>) vri).get();
          if (vri != null) Reflect.call(vri, "windowFocusChanged", true);
        } catch (android.os.RemoteException e) {
          throw new IllegalStateException(e);
        }
      });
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
        "clearTouchableRegion", "onRectangleOnScreenRequested", "updateTapExcludeRegion",
        "reportDecorViewGestureInterceptionChanged", "relayoutAsync");
    session = s;
    return s;
  }
}
