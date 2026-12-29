// Which permissions the app has: what a phone's permission manager says of an app installed a moment ago.
package simee.host

import android.content.pm.PackageManager
import android.content.pm.PermissionInfo
import android.content.pm.permission.SplitPermissionInfoParcelable
import android.provider.Settings
import java.io.File
import org.xmlpull.v1.XmlPullParser

/**
 * A normal permission the manifest asks for is granted from the start, one the user has to allow only once the app has
 * asked ([ask]), and any other never. [resources] is the image's framework-res.apk, whose manifest says which are
 * which; platform.xml, beside it, says which permission brings others with it for an app built for an older Android.
 */
class Permissions(resources: File) {
  /** Set once the app's manifest has been read, which asks for [splits] already. */
  var app: App? = null

  /** The system's own, by name. */
  val system by lazy { defined(resources) }
  private val splits = splits(resources.resolveSibling("platform.xml"))
  private val allowed = HashSet<String>()

  private fun info(name: String): PermissionInfo? = app?.permissions?.get(name) ?: system[name]

  /** Whether it is one the user decides on. */
  private fun dangerous(name: String) = info(name)?.protection == PermissionInfo.PROTECTION_DANGEROUS

  /** An app built for Android 5 or older is given the user's ones at once. */
  @Synchronized
  private fun has(name: String): Boolean {
    val app = app ?: return false
    if (name !in app.requested) return false
    // The app's own are signed as the app is.
    if (name in app.permissions && !dangerous(name)) return true
    return info(name)?.protection == PermissionInfo.PROTECTION_NORMAL || dangerous(name) && (name in allowed || app.info.targetSdkVersion < 23)
  }

  fun check(name: Any?): Int = if (has(name as String)) PackageManager.PERMISSION_GRANTED else PackageManager.PERMISSION_DENIED

  /** The user is asked, and allows it. The answers, as an activity gets them. */
  @Synchronized
  fun ask(names: Array<out String>): IntArray {
    names.filterTo(allowed) { it in app!!.requested && dangerous(it) }
    return IntArray(names.size) { check(names[it]) }
  }

  /** Whether it is one the user gives in the settings, on a screen of its own: all files, drawing over other apps. Only [operation] says it is given. */
  private fun special(name: String) = info(name)?.let { it.protectionFlags and PermissionInfo.PROTECTION_FLAG_APPOP != 0 } == true

  /** The run was asked to start with these given. */
  @Synchronized
  fun give(names: List<String>) {
    for (n in names) {
      require(n in app!!.requested) { "`grant` names $n, which the app's manifest doesn't ask for" }
      require(has(n) || dangerous(n) || special(n)) { "`grant` names $n, which no user can give" }
      allowed += n
    }
  }

  /** The app opens the settings' screen for one, and the user gives it there. Its name, or null for another screen. */
  @Synchronized
  fun askSettings(action: String?): String? = SCREENS[action]?.takeIf { it in app!!.requested && special(it) }?.also { allowed += it }

  /** The roles the user has given the app, by asking for them: that it is the phone's app for messages, say. */
  private val held = HashSet<String>()

  /** The user is asked for a role, and gives it, if a phone has it. */
  @Synchronized
  fun askRole(name: String?): Boolean = name in ROLES && held.add(name!!).let { true }

  /** The role manager's. Nobody else has a role here. */
  val roles: Map<String, Answer> =
    mapOf(
      "isRoleAvailableAsUser" to { a -> a[0] in ROLES },
      "isRoleHeldAsUser" to { a -> synchronized(this) { a[0] in held } && a[1] == app?.name },
      "getSmsRoleHolder" to { _ -> app?.name?.takeIf { synchronized(this) { "android.app.role.SMS" in held } } },
    )

  private fun checkOf(pkg: Any?, name: Any?) = if (pkg == app?.name) check(name) else PackageManager.PERMISSION_DENIED

  /** What the app-ops manager says of an operation of the app's: allowed (0) or ignored (1) as the permission the user gives for it, or until
   * it is given what a phone starts with, often 3: to be decided by a permission, as for all files or drawing over others. */
  fun operation(code: Int): Int {
    val asked = android.app.AppOpsManager.opToPermission(code)
    return when {
      asked != null && dangerous(asked) -> if (has(asked)) 0 else 1
      asked != null && synchronized(this) { asked in allowed } -> 0
      else -> android.app.AppOpsManager.opToDefaultMode(code)
    }
  }

  /** The activity manager's, for this app's process and for the system's. */
  val process: Map<String, Answer> =
    listOf("checkPermission", "checkPermissionForDevice").associateWith { _ -> { a: Array<out Any?> ->
      val uid = a[2] as Int
      if (uid == android.os.Process.myUid()) check(a[0]) else if (uid == 0 || uid == android.os.Process.SYSTEM_UID) 0 else PackageManager.PERMISSION_DENIED
    } }

  /** The package manager's. */
  val packages: Map<String, Answer> = mapOf("checkPermission" to { a -> checkOf(a[1], a[0]) })

  val answers: Map<String, Answer> =
    mapOf(
      "getSplitPermissions" to { _ -> splits },
      "checkPermission" to { a -> checkOf(a[0], a[1]) },
      "checkUidPermission" to { a -> process.getValue("checkPermission")(arrayOf(a[1], 0, a[0])) },
      "getPermissionInfo" to { a -> info(a[0] as String) },
      // Only of one the user has refused, and nothing is refused here.
      "shouldShowRequestPermissionRationale" to { _ -> false },
    )

  /** The permissions the system's manifest defines. PackageParser refuses that manifest: it has flags newer than the parser. */
  private fun defined(resources: File): Map<String, PermissionInfo> {
    val made = HashMap<String, PermissionInfo>()
    manifest(resources).second.use { p ->
      while (true) {
        val event = p.next()
        if (event == XmlPullParser.END_DOCUMENT) return made
        if (event != XmlPullParser.START_TAG || p.name != "permission") continue
        @Suppress("DEPRECATION")
        val one =
          PermissionInfo().apply {
            name = p.getAttributeValue(ANDROID, "name")
            packageName = "android"
            group = p.getAttributeValue(ANDROID, "permissionGroup")
            protectionLevel = PermissionInfo.fixProtectionLevel(p.getAttributeIntValue(ANDROID, "protectionLevel", PermissionInfo.PROTECTION_NORMAL))
            flags = p.getAttributeIntValue(ANDROID, "permissionFlags", 0)
            labelRes = p.getAttributeResourceValue(ANDROID, "label", 0)
            descriptionRes = p.getAttributeResourceValue(ANDROID, "description", 0)
          }
        made[one.name] = one
      }
    }
  }

  /** SystemConfig's reading of `<split-permission name targetSdk><new-permission name/></split-permission>`. */
  private fun splits(xml: File): List<SplitPermissionInfoParcelable> {
    val made = ArrayList<SplitPermissionInfoParcelable>()
    val p = android.util.Xml.newPullParser()
    xml.inputStream().use { from ->
      p.setInput(from, null)
      var name: String? = null
      var sdk = 0
      val new = ArrayList<String>()
      while (true) {
        when (p.next()) {
          XmlPullParser.END_DOCUMENT -> return made
          XmlPullParser.START_TAG ->
            if (p.name == "split-permission") {
              name = p.getAttributeValue(null, "name")
              sdk = p.getAttributeValue(null, "targetSdk")?.toIntOrNull() ?: (android.os.Build.VERSION_CODES.CUR_DEVELOPMENT + 1)
              new.clear()
            } else if (p.name == "new-permission" && name != null) new += p.getAttributeValue(null, "name")
          XmlPullParser.END_TAG ->
            if (p.name == "split-permission") {
              if (name != null && new.isNotEmpty()) made += SplitPermissionInfoParcelable(name, ArrayList(new), sdk)
              name = null
            }
        }
      }
    }
  }
}

/** The settings' screens with one switch for the app, and the permission it gives. */
private val SCREENS =
  mapOf(
    Settings.ACTION_MANAGE_APP_ALL_FILES_ACCESS_PERMISSION to "android.permission.MANAGE_EXTERNAL_STORAGE",
    Settings.ACTION_MANAGE_ALL_FILES_ACCESS_PERMISSION to "android.permission.MANAGE_EXTERNAL_STORAGE",
    Settings.ACTION_MANAGE_WRITE_SETTINGS to "android.permission.WRITE_SETTINGS",
    Settings.ACTION_MANAGE_OVERLAY_PERMISSION to "android.permission.SYSTEM_ALERT_WINDOW",
    Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES to "android.permission.REQUEST_INSTALL_PACKAGES",
    Settings.ACTION_REQUEST_SCHEDULE_EXACT_ALARM to "android.permission.SCHEDULE_EXACT_ALARM",
    Settings.ACTION_REQUEST_MANAGE_MEDIA to "android.permission.MANAGE_MEDIA",
  )

/** The roles a phone has for an app the user picks, read from one with Android 16. */
private val ROLES =
  setOf("ASSISTANT", "BROWSER", "CALL_REDIRECTION", "CALL_SCREENING", "DIALER", "EMERGENCY", "HOME", "SMS", "WALLET").map { "android.app.role.$it" }.toSet()
