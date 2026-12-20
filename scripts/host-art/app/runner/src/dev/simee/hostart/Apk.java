package dev.simee.hostart;

import android.content.ComponentName;
import android.content.pm.ActivityInfo;
import android.content.pm.ApplicationInfo;
import android.content.pm.PackageInfo;
import android.content.pm.PackageManager;
import com.android.internal.pm.parsing.PackageInfoCommonUtils;
import com.android.internal.pm.parsing.PackageParser2;
import com.android.internal.pm.parsing.pkg.ParsedPackage;
import java.io.File;
import java.util.Collections;
import java.util.Set;

/**
 * The app's package as the framework's own parser reads it from the APK (the code PackageManager's
 * getPackageArchiveInfo runs), then given the host's paths: the install a device's PackageManager
 * would have made.
 */
final class Apk {
  final String path;
  final PackageInfo info;
  final ApplicationInfo app;
  final File dataDir;

  private Apk(String path, PackageInfo info, File dataDir) {
    this.path = path;
    this.info = info;
    this.app = info.applicationInfo;
    this.dataDir = dataDir;
  }

  static Apk load(String path, File dataRoot) throws Exception {
    File apk = new File(path).getAbsoluteFile();
    PackageParser2 parser = new PackageParser2(null, null, null, new PackageParser2.Callback() {
      @Override
      public boolean hasFeature(String feature) {
        return false;
      }

      @Override
      public Set<String> getHiddenApiWhitelistedApps() {
        return Collections.emptySet();
      }

      @Override
      public Set<String> getInstallConstraintsAllowlist() {
        return Collections.emptySet();
      }

      @Override
      public boolean isChangeEnabled(long changeId, ApplicationInfo appInfo) {
        return false;
      }
    });
    PackageInfo info;
    try {
      ParsedPackage pp = parser.parsePackage(apk, 0, false);
      pp.hideAsFinal();
      long flags = PackageManager.GET_ACTIVITIES | PackageManager.GET_SERVICES | PackageManager.GET_RECEIVERS
          | PackageManager.GET_PROVIDERS | PackageManager.GET_META_DATA | PackageManager.GET_PERMISSIONS
          | PackageManager.MATCH_DIRECT_BOOT_AWARE | PackageManager.MATCH_DIRECT_BOOT_UNAWARE;
      info = PackageInfoCommonUtils.generate(pp, flags, 0);
    } finally {
      parser.close();
    }
    if (info == null) throw new IllegalStateException("the framework could not parse " + apk);
    File data = new File(dataRoot, info.packageName);
    File libs = new File(data, "lib");
    data.mkdirs();
    libs.mkdirs();
    ApplicationInfo ai = info.applicationInfo;
    ai.sourceDir = apk.getPath();
    ai.publicSourceDir = apk.getPath();
    ai.dataDir = data.getPath();
    ai.deviceProtectedDataDir = data.getPath();
    ai.credentialProtectedDataDir = data.getPath();
    ai.nativeLibraryDir = libs.getPath();
    // The process the app runs in is the host user's: its uid is the app's.
    ai.uid = android.os.Process.myUid();
    ai.enabled = true;
    ai.processName = info.packageName;
    ai.flags |= ApplicationInfo.FLAG_INSTALLED | ApplicationInfo.FLAG_HAS_CODE;
    return new Apk(apk.getPath(), info, data);
  }

  /** The named Activity, or the first one the manifest declares. */
  ActivityInfo launcher(String name) {
    if (info.activities == null || info.activities.length == 0) throw new IllegalStateException("no activities in " + path);
    return name != null ? activity(name) : info.activities[0];
  }

  /** Activities by the names the manifest gave them: full, or with a leading dot. */
  ActivityInfo activity(String name) {
    String full = name.startsWith(".") ? info.packageName + name : name;
    for (ActivityInfo a : info.activities) {
      if (a.name.equals(full)) return a;
    }
    throw new IllegalArgumentException("no activity " + name + " in " + info.packageName);
  }

  ActivityInfo activity(ComponentName c) {
    return activity(c.getClassName());
  }
}
