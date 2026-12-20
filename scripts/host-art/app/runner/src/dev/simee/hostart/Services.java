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
    @SuppressWarnings("unchecked")
    Map<String, IBinder> sCache = (Map<String, IBinder>) Reflect.getStatic(ServiceManager.class, "sCache");
    sCache.putAll(cache);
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
    s.ignore("publishContentProviders");
    return s;
  }

  static void bindApplication(IApplicationThread t) throws Exception {
    ApplicationInfo ai = apk.app;
    Configuration cfg = device.configuration();
    t.bindApplication(
        ai.processName, ai, null, null, false,
        ProviderInfoList.fromList(new ArrayList<ProviderInfo>()),
        null, null, null, null, null,
        0, false, false, false, false,
        cfg, CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO, null, new Bundle(), "unknown",
        null, null, new long[0], new long[0], null, null, 0L, 0L);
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
    return s;
  }

  static Fakes.Service displayManager() {
    Fakes.Service s = Fakes.service("display", "android.hardware.display.IDisplayManager");
    s.answer("getDisplayInfo", args -> (Integer) args[0] == 0 ? device.displayInfo() : null);
    s.answer("getDisplayIds", args -> new int[] {0});
    s.ignore("registerCallback", "registerCallbackWithEventMask");
    return s;
  }

  static Fakes.Service packageManager() {
    Fakes.Service s = Fakes.service("package", "android.content.pm.IPackageManager");
    s.answer("getApplicationInfo", args -> apk.info.packageName.equals(args[0]) ? apk.app : null);
    s.answer("getPackageInfo", args -> apk.info.packageName.equals(args[0]) ? apk.info : null);
    s.answer("getActivityInfo", args -> {
      ComponentName c = (ComponentName) args[0];
      return apk.info.packageName.equals(c.getPackageName()) ? apk.activity(c) : null;
    });
    return s;
  }
}
