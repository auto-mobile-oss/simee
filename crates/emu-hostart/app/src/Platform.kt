// The system's own package, "android".
package simee.host

import android.content.pm.ApplicationInfo
import android.content.pm.PackageInfo
import android.content.pm.PackageManager
import android.content.pm.Signature
import android.content.pm.SigningDetails
import android.content.pm.SigningInfo
import java.io.File

/**
 * What the package manager says of "android", the one package every phone has beside the app: its version, its
 * permissions and who signed it. Apps ask who signed the system to know a caller that is part of it. [resources] is the image's
 * framework-res.apk and [signers] its certificates.
 */
class Platform(private val resources: File, val signers: List<Signature>, private val permissions: Permissions) {
  val application by lazy {
    ApplicationInfo().apply {
      packageName = NAME
      processName = "system"
      uid = android.os.Process.SYSTEM_UID
      sourceDir = resources.path
      publicSourceDir = resources.path
      dataDir = "/data/system"
      flags = ApplicationInfo.FLAG_SYSTEM or ApplicationInfo.FLAG_PERSISTENT or ApplicationInfo.FLAG_INSTALLED
      minSdkVersion = android.os.Build.VERSION.SDK_INT
      targetSdkVersion = android.os.Build.VERSION.SDK_INT
      enabled = true
    }
  }

  fun info(flags: Long) =
    PackageInfo().also {
      it.packageName = NAME
      it.applicationInfo = application
      it.versionName = android.os.Build.VERSION.RELEASE
      it.setLongVersionCode(android.os.Build.VERSION.SDK_INT.toLong())
      @Suppress("DEPRECATION")
      it.sharedUserId = "android.uid.system"
      it.signedBy(signers, flags)
      if (flags and PackageManager.GET_PERMISSIONS.toLong() != 0L) it.permissions = permissions.system.values.toTypedArray()
    }

  companion object {
    const val NAME = "android"
  }
}

/** The hardware this phone has. What it hasn't, a camera, a SIM, sensors, a finger's reader, an app is told so and can do without. */
val FEATURES =
  setOf(
    PackageManager.FEATURE_TOUCHSCREEN, PackageManager.FEATURE_TOUCHSCREEN_MULTITOUCH, PackageManager.FEATURE_TOUCHSCREEN_MULTITOUCH_DISTINCT,
    PackageManager.FEATURE_TOUCHSCREEN_MULTITOUCH_JAZZHAND, PackageManager.FEATURE_FAKETOUCH, PackageManager.FEATURE_SCREEN_PORTRAIT,
    PackageManager.FEATURE_SCREEN_LANDSCAPE, PackageManager.FEATURE_WIFI, PackageManager.FEATURE_WIFI_DIRECT, PackageManager.FEATURE_AUDIO_OUTPUT,
    PackageManager.FEATURE_RAM_NORMAL, PackageManager.FEATURE_INPUT_METHODS,
    // An empty one, which says of itself that it stands in (WebView.kt).
    PackageManager.FEATURE_WEBVIEW,
  )

/** Who signed it, for the caller whose [flags] ask. */
fun PackageInfo.signedBy(signers: List<Signature>, flags: Long) {
  if (signers.isEmpty()) return
  @Suppress("DEPRECATION")
  if (flags and PackageManager.GET_SIGNATURES.toLong() != 0L) signatures = signers.toTypedArray()
  if (flags and PackageManager.GET_SIGNING_CERTIFICATES.toLong() != 0L) {
    signingInfo = SigningInfo(SigningDetails(signers.toTypedArray(), SigningDetails.SignatureSchemeVersion.SIGNING_BLOCK_V2))
  }
}
