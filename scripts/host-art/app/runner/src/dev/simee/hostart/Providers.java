package dev.simee.hostart;

import android.app.ContentProviderHolder;
import android.content.pm.ApplicationInfo;
import android.content.pm.ProviderInfo;
import android.os.Bundle;
import android.provider.Settings;
import java.util.HashMap;
import java.util.Map;

/**
 * The content providers other packages own, as a device's activity manager hands them out: only
 * Settings, which the framework itself reads (Settings.Global.getInt in PhoneWindow, text and
 * animation scales), answering what it holds: its defaults are the app's own defaults (a key it
 * has no value for is answered with no value, as a fresh device's database would for most).
 */
final class Providers {
  private Providers() {}

  /** Keys with a value on a fresh device that the framework reads. */
  private static final Map<String, String> SETTINGS = new HashMap<>();

  static {
    SETTINGS.put("window_animation_scale", "1.0");
    SETTINGS.put("transition_animation_scale", "1.0");
    SETTINGS.put("animator_duration_scale", "1.0");
  }

  private static Fakes.Service settings;

  /** The holder the activity manager returns for a provider authority, or null for one nobody here owns. */
  static ContentProviderHolder holder(String authority) {
    if (!"settings".equals(authority)) return null;
    ProviderInfo info = new ProviderInfo();
    info.name = "com.android.providers.settings.SettingsProvider";
    info.authority = "settings";
    info.packageName = "com.android.providers.settings";
    info.exported = true;
    info.applicationInfo = new ApplicationInfo();
    info.applicationInfo.packageName = info.packageName;
    ContentProviderHolder h = new ContentProviderHolder(info);
    h.provider = (android.content.IContentProvider) settings().proxy;
    h.noReleaseNeeded = true;
    return h;
  }

  private static synchronized Fakes.Service settings() {
    if (settings == null) {
      settings = Fakes.service("settings", "android.content.IContentProvider");
      settings.answer("call", args -> {
        // call(attributionSource, authority, method, arg, extras), or the 4-argument default.
        int at = args.length == 5 ? 2 : 1;
        String method = (String) args[at];
        String arg = (String) args[at + 1];
        Bundle out = new Bundle();
        if (method.startsWith("GET_")) {
          out.putString(Settings.NameValueTable.VALUE, SETTINGS.get(arg));
        } else if (method.startsWith("PUT_")) {
          Bundle extras = (Bundle) args[at + 2];
          SETTINGS.put(arg, extras == null ? arg : extras.getString(Settings.NameValueTable.VALUE));
        } else if (method.startsWith("LIST_")) {
          out.putSerializable(Settings.NameValueTable.VALUE, new HashMap<String, String>());
        }
        return out;
      });
    }
    return settings;
  }
}
