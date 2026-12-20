package dev.simee.hostart;

import android.view.ViewRootImpl;

/** Debugging aid: where a window's ViewRootImpl stands (why a frame isn't coming). */
final class Diag {
  private Diag() {}

  static String vri() throws Exception {
    ViewRootImpl r = Input.root();
    return Main.call(5000, () -> {
      StringBuilder sb = new StringBuilder();
      for (String f : new String[] {"mAdded", "mFirst", "mLayoutRequested", "mTraversalScheduled", "mWillDrawSoon",
          "mIsDrawing", "mReportNextDraw", "mWindowsDrawn", "mNewSurfaceNeeded", "mFullRedrawNeeded", "mApplyInsetsRequested",
          "mDrawsNeeded", "mPendingDragResizing", "mViewVisibility", "mStopped", "mAppVisible", "mIsAnimating", "mWidth", "mHeight",
          "mSyncSeqId", "mLastSyncSeqId", "mDrawingAllowed", "mHasPendingTransactions"}) {
        try {
          sb.append(f).append('=').append(Reflect.get(r, f)).append(' ');
        } catch (RuntimeException e) {
          sb.append(f).append("=? ");
        }
      }
      Object surf = Reflect.get(r, "mSurface");
      sb.append("surfaceValid=").append(((android.view.Surface) surf).isValid()).append(' ');
      Object tr = Reflect.get(Reflect.get(r, "mAttachInfo"), "mThreadedRenderer");
      sb.append("renderer=").append(tr);
      if (tr != null) {
        sb.append(" enabled=").append(Reflect.call(tr, "isEnabled")).append(" requested=").append(Reflect.call(tr, "isRequested"));
      }
      return sb.toString();
    });
  }
}
