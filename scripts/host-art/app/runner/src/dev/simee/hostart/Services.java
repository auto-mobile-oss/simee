package dev.simee.hostart;

import android.app.IActivityClientController;
import android.app.IApplicationThread;
import android.content.ComponentName;
import android.content.Intent;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.ProviderInfo;
import android.content.pm.ProviderInfoList;
import android.content.res.CompatibilityInfo;
import android.content.res.Configuration;
import android.os.Bundle;
import android.os.IBinder;
import android.os.Looper;
import android.os.ServiceManager;
import com.android.internal.os.ApplicationSharedMemory;
import java.lang.reflect.Proxy;
import java.util.ArrayList;
import java.util.HashMap;
import java.util.Map;

/**
 * Installs the fakes: the services an app process reaches through ServiceManager, answering what
 * the app and the framework in its process ask and nothing else. Which calls a run needed is
 * listed in the report ({@link Fakes#CALLS}).
 */
final class Services {
  private Services() {}

  static Config config;
  static Device device;
  static Apk apk;
  static Fakes.Service am, atm, wm, session, clientController;

  static void install(Config cfg, Device dev, Apk a) throws Exception {
    config = cfg;
    device = dev;
    apk = a;
    Map<String, IBinder> cache = new HashMap<>();

    // Names the framework asks the service manager for that no fake answers: logged, then null.
    Fakes.Service sm = Fakes.service("servicemanager", "android.os.IServiceManager");
    sm.answer("getService", args -> missing("getService", (String) args[0]));
    sm.answer("checkService", args -> missing("checkService", (String) args[0]));
    sm.answer("waitForService", args -> missing("waitForService", (String) args[0]));
    // getService2 and checkService2 answer a Service union: "no binder" is the one holding null.
    sm.answer("getService2", args -> noService("getService2", (String) args[0]));
    sm.answer("checkService2", args -> noService("checkService2", (String) args[0]));
    sm.answer("isDeclared", args -> false);
    Reflect.setStatic(ServiceManager.class, "sServiceManager", sm.proxy);

    clientController = clientController();
    am = activityManager();
    atm = activityTaskManager();
    wm = windowManager();
    cache.put("activity", am.binder);
    cache.put("activity_task", atm.binder);
    cache.put("window", wm.binder);
    cache.put("display", displayManager().binder);
    cache.put("package", packageManager().binder);
    cache.put("input_method", inputMethod().binder);
    cache.put("input", inputManager().binder);
    cache.put("content", contentService().binder);
    @SuppressWarnings("unchecked")
    Map<String, IBinder> sCache = (Map<String, IBinder>) Reflect.getStatic(ServiceManager.class, "sCache");
    sCache.putAll(cache);
  }

  static Object noService(String call, String name) {
    missing(call, name);
    return android.os.Service.serviceWithMetadata(new android.os.ServiceWithMetadata());
  }

  static Object missing(String call, String name) {
    Log.i("service manager " + call + "(" + name + ") has no fake: answering null");
    return null;
  }

  // ---- activity manager and activity task manager ----

  static Fakes.Service activityManager() {
    Fakes.Service s = Fakes.service("activity", "android.app.IActivityManager");
    s.answer("attachApplication", args -> {
      IApplicationThread t = (IApplicationThread) args[0];
      bindApplication(t);
      Tasks.init(t, apk, device.configuration(), (IActivityClientController) clientController.proxy);
      ComponentName main = new ComponentName(apk.info.packageName, apk.launcher(config.activity).name);
      Intent intent = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER).setComponent(main);
      Tasks.start(intent, null, -1);
      return null;
    });
    s.answer("getContentProvider", args -> Providers.holder((String) args[2]));
    s.ignore("publishContentProviders", "finishAttachApplication", "setRenderThread");
    // The framework reports a "what a terrible failure" here (Log.wtf) instead of crashing; say what.
    s.answer("handleApplicationWtf", args -> {
      android.app.ApplicationErrorReport.CrashInfo ci = (android.app.ApplicationErrorReport.CrashInfo) args[3];
      String st = ci.stackTrace == null ? "" : ci.stackTrace.substring(0, Math.min(600, ci.stackTrace.length()));
      Log.i("WTF " + args[1] + ": " + ci.exceptionClassName + ": " + ci.exceptionMessage + "\n" + st);
      return false;
    });
    return s;
  }

  private static ApplicationSharedMemory shared;

  /** The region system_server would own and hand every app process (its natives are libsimee_host's). */
  static synchronized ApplicationSharedMemory sharedMemory() {
    if (shared == null) shared = ApplicationSharedMemory.create();
    return shared;
  }

  static void bindApplication(IApplicationThread t) throws Exception {
    ApplicationInfo ai = apk.app;
    Configuration cfg = device.configuration();
    t.bindApplication(
        ai.processName, ai, null, null, false,
        // The app's own providers, which the process installs before Application.onCreate.
        ProviderInfoList.fromList(apk.info.providers == null ? new ArrayList<ProviderInfo>() : new ArrayList<>(java.util.Arrays.asList(apk.info.providers))),
        null, null, null, null, null,
        0, false, false, false, false,
        cfg, CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO, null, new Bundle(), "unknown",
        null, null, new long[0], new long[0], null, sharedMemory().getReadOnlyFileDescriptor(), 0L, 0L);
  }

  static Fakes.Service activityTaskManager() {
    Fakes.Service s = Fakes.service("activity_task", "android.app.IActivityTaskManager");
    s.answer("getActivityClientController", args -> clientController.proxy);
    s.answer("startActivity", args -> {
      Intent intent = (Intent) args[3];
      IBinder resultTo = (IBinder) args[5];
      int requestCode = (Integer) args[7];
      Tasks.start(intent, resultTo, requestCode);
      return 0;
    });
    return s;
  }

  static Fakes.Service clientController() {
    Fakes.Service s = Fakes.service("activity_client", "android.app.IActivityClientController");
    s.answer("getDisplayId", args -> 0);
    s.answer("finishActivity", args -> Tasks.finish((IBinder) args[0], (Integer) args[1], (Intent) args[2]));
    s.answer("activityDestroyed", args -> {
      Tasks.destroyed((IBinder) args[0]);
      return null;
    });
    s.ignore("activityIdle", "activityResumed", "activityPaused", "activityStopped", "activityTopResumedStateLost",
        "reportActivityFullyDrawn", "setTaskDescription", "reportSizeConfigurations", "activityRelaunched");
    return s;
  }

  // ---- window manager and its session ----

  static Fakes.Service windowManager() {
    Fakes.Service s = Fakes.service("window", "android.view.IWindowManager");
    s.answer("openSession", args -> Windows.session().proxy);
    s.answer("hasNavigationBar", args -> false); // no system bars: the fake relayout reports no insets
    s.answer("getCurrentAnimatorScale", args -> 1f);
    s.answer("getAnimationScale", args -> 1f);
    s.answer("getAnimationScales", args -> new float[] {1f, 1f, 1f});
    return s;
  }

  /** Content observers need no one to tell them anything: nothing else changes content here. */
  static Fakes.Service contentService() {
    Fakes.Service s = Fakes.service("content", "android.content.IContentService");
    s.ignore("registerContentObserver", "unregisterContentObserver", "notifyChange");
    return s;
  }

  /** The input manager: one touch screen, no other device; events reach the window through Input.java. */
  static Fakes.Service inputManager() {
    Fakes.Service s = Fakes.service("input", "android.hardware.input.IInputManager");
    s.answer("getVelocityTrackerStrategy", args -> null); // the default strategy
    s.answer("getInputDeviceIds", args -> new int[0]);
    s.answer("getInputDevice", args -> null);
    s.answer("isInTabletMode", args -> -1); // SW_STATE_UNKNOWN
    s.answer("getMousePointerSpeed", args -> 0);
    s.ignore("registerInputDevicesChangedListener", "registerTabletModeChangedListener",
        "registerKeyboardBacklightListener", "registerStickyModifierStateListener",
        "registerKeyGestureEventListener", "registerKeyEventActivityListener");
    return s;
  }

  /** No input method is installed: the client is told so, and text comes from Input.text instead. */
  static Fakes.Service inputMethod() {
    Fakes.Service s = Fakes.service("input_method", "com.android.internal.view.IInputMethodManager");
    s.answer("startInputOrWindowGainedFocus",
        args -> Reflect.getStatic(Reflect.cls("com.android.internal.inputmethod.InputBindResult"), "NO_IME"));
    s.answer("getInputMethodWindowVisibleHeight", args -> 0);
    s.answer("isImeTraceEnabled", args -> false);
    s.answer("showSoftInput", args -> false);
    s.answer("hideSoftInput", args -> false);
    s.ignore("addClient", "removeClient", "startInputOrWindowGainedFocusAsync", "reportPerceptibleAsync",
        "removeImeSurfaceFromWindowAsync", "finishInputAsync", "prepareStartStylusHandwriting");
    return s;
  }

  static Fakes.Service displayManager() {
    Fakes.Service s = Fakes.service("display", "android.hardware.display.IDisplayManager");
    s.answer("getDisplayInfo", args -> (Integer) args[0] == 0 ? device.displayInfo() : null);
    s.answer("getDisplayIds", args -> new int[] {0});
    s.answer("getPreferredWideGamutColorSpaceId", args -> android.graphics.ColorSpace.Named.DISPLAY_P3.ordinal());
    s.answer("getOverlaySupport", args -> android.hardware.OverlayProperties.getDefault());
    s.ignore("registerCallback", "registerCallbackWithEventMask");
    return s;
  }

  /** The features this host's device has: a touch screen in either orientation, and no more. */
  static final java.util.Set<String> FEATURES = new java.util.HashSet<>(java.util.Arrays.asList(
      "android.hardware.touchscreen", "android.hardware.touchscreen.multitouch",
      "android.hardware.touchscreen.multitouch.distinct", "android.hardware.touchscreen.multitouch.jazzhand",
      "android.hardware.screen.portrait", "android.hardware.screen.landscape", "android.software.input_methods"));

  static Fakes.Service packageManager() {
    Fakes.Service s = Fakes.service("package", "android.content.pm.IPackageManager");
    s.answer("getApplicationInfo", args -> apk.info.packageName.equals(args[0]) ? apk.app : null);
    s.answer("getPackageInfo", args -> apk.info.packageName.equals(args[0]) ? apk.info : null);
    s.answer("getPackagesForUid", args -> (Integer) args[0] == apk.app.uid ? new String[] {apk.info.packageName} : null);
    s.answer("getProviderInfo", args -> {
      ComponentName c = (ComponentName) args[0];
      for (ProviderInfo p : apk.info.providers == null ? new ProviderInfo[0] : apk.info.providers) {
        if (p.name.equals(c.getClassName())) return p;
      }
      return null;
    });
    s.answer("getSdkSandboxPackageName", args -> "com.google.android.sdksandbox");
    s.answer("hasSystemFeature", args -> FEATURES.contains((String) args[0]));
    s.ignore("notifyDexLoad", "notifyPackageUse"); // dex usage reports: nothing to record
    s.answer("getActivityInfo", args -> {
      ComponentName c = (ComponentName) args[0];
      return apk.info.packageName.equals(c.getPackageName()) ? apk.activity(c) : null;
    });
    return s;
  }
}
