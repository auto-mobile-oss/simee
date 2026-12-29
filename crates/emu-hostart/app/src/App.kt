// The APK as an installed app: what the package manager says about it.
package simee.host

import android.content.ComponentName
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.ApplicationInfo
import android.content.pm.ComponentInfo
import android.content.pm.InstallSourceInfo
import android.content.pm.PackageManager
import android.content.pm.PackageParser
import android.content.pm.ParceledListSlice
import android.content.pm.ProviderInfo
import android.content.pm.ResolveInfo
import android.content.pm.ServiceInfo
import android.content.pm.SharedLibraryInfo
import android.content.pm.Signature
import android.content.pm.VersionedPackage
import android.content.pm.pkg.FrameworkPackageUserState
import java.io.File

/**
 * The installed app, as the package manager would describe it, from its own manifest. [from] is its APK, or a directory
 * with its base and splits, and [signers] whose certificates it is signed with; none of an unsigned one, or one signed
 * only the way Android 6 knows. [framework] is where the image's shared libraries are.
 */
class App(from: File, data: File, private val framework: File, private val allowed: Permissions, private val signers: List<Signature>, private val platform: Platform) {
  private val pkg = PackageParser().parsePackage(from, 0)
  private val splits: Array<String>? = pkg.splitCodePaths

  /** Its APKs, the base first. */
  val apks: List<File> = (listOf(pkg.baseCodePath) + splits.orEmpty()).map(::File)

  /** The APKs whose dex files the runtime has opened for the app, for which it checked each byte of them. */
  fun opened(): List<String> {
    val loader = android.app.ActivityThread.currentApplication()?.classLoader
    val kind = dalvik.system.BaseDexClassLoader::class.java
    // Not `is`: R8 can't read the framework, takes this for no kind of ClassLoader and makes the answer false.
    if (!kind.isInstance(loader)) return emptyList()
    val list = field(kind, "pathList").get(loader)!!
    val elements = field(list.javaClass, "dexElements").get(list) as Array<*>
    return elements.mapNotNull { e -> (field(e!!.javaClass, "dexFile").get(e) as dalvik.system.DexFile?)?.name }
  }

  private val state = FrameworkPackageUserState.DEFAULT

  /** What the manifest says of Back, by activity, and for the whole app by "": PackageParser is older than that. */
  private val back: Map<String, Boolean> = HashMap<String, Boolean>().apply {
    val assets = android.content.res.AssetManager::class.java.getDeclaredConstructor().newInstance()
    val resources = android.content.res.Resources(assets, null, null)
    for (apk in apks) {
      val cookie = method(assets.javaClass, "addAssetPath", 1).on(assets, apk.path) as Int
      assets.openXmlResourceParser(cookie, "AndroidManifest.xml").use { p ->
        while (p.next() != org.xmlpull.v1.XmlPullParser.END_DOCUMENT) {
          if (p.eventType != org.xmlpull.v1.XmlPullParser.START_TAG || p.name != "application" && p.name != "activity") continue
          fun at(attribute: Int) = (0 until p.attributeCount).firstOrNull { p.getAttributeNameResource(it) == attribute }
          val i = at(android.R.attr.enableOnBackInvokedCallback) ?: continue
          val on = p.getAttributeResourceValue(i, 0).let { if (it != 0) resources.getBoolean(it) else p.getAttributeBooleanValue(i, false) }
          val name = if (p.name == "activity") at(android.R.attr.name)?.let { p.getAttributeValue(it) } ?: continue else ""
          put(if (name.startsWith(".")) pkg.packageName + name else if (name.isEmpty() || '.' in name) name else "${pkg.packageName}.$name", on)
        }
      }
    }
    assets.close()
  }
  val info: ApplicationInfo =
    PackageParser.generateApplicationInfo(pkg, FLAGS, state, 0).apply {
      sourceDir = pkg.baseCodePath
      publicSourceDir = pkg.baseCodePath
      splitNames = pkg.splitNames
      splitSourceDirs = splits
      splitPublicSourceDirs = splits
      dataDir = data.path
      credentialProtectedDataDir = data.path
      deviceProtectedDataDir = data.path
      nativeLibraryDir = File(data, "lib").path
      uid = android.os.Process.myUid()
      processName = processName ?: packageName
      flags = flags or ApplicationInfo.FLAG_INSTALLED
      // Android 16 turned it on for the apps built for it.
      if (back[""] ?: (targetSdkVersion >= 36 && android.os.Build.VERSION.SDK_INT >= 36)) privateFlagsExt = privateFlagsExt or ApplicationInfo.PRIVATE_FLAG_EXT_ENABLE_ON_BACK_INVOKED_CALLBACK
      sharedLibraryInfos = libraries(targetSdkVersion).ifEmpty { null }
      sharedLibraryFiles = sharedLibraryInfos?.map { it.path }?.toTypedArray()
    }

  /**
   * The image's shared libraries the manifest names, which are asked for a class before the app's own code, and those
   * Android gives an app built for an older version unasked. The image's other JARs have no dot in their names.
   */
  private fun libraries(target: Int): List<SharedLibraryInfo> {
    val names = LinkedHashSet<String>()
    if (target < 28) names += "org.apache.http.legacy"
    if (target < 30) names += "android.test.base"
    names += pkg.usesLibraries.orEmpty() + pkg.usesOptionalLibraries.orEmpty()
    if ("android.test.runner" in names) names += listOf("android.test.base", "android.test.mock")
    return names.filter { '.' in it && '/' !in it }.map { it to File(framework, "$it.jar") }.filter { it.second.isFile }.map { (name, jar) ->
      val undefined = SharedLibraryInfo.VERSION_UNDEFINED.toLong()
      SharedLibraryInfo(jar.path, null, null, name, undefined, SharedLibraryInfo.TYPE_BUILTIN, VersionedPackage("android", 0L), null, null, false)
    }
  }
  val name: String = pkg.packageName

  /** The permissions the manifest asks for, and those it defines. */
  val requested: List<String> = pkg.requestedPermissions
  val permissions = pkg.permissions.associate { it.info.name to it.info }
  private val activities =
    pkg.activities.map { a ->
      PackageParser.generateActivityInfo(a, FLAGS, state, 0).own().apply {
        val on = back[targetActivity ?: name] ?: return@apply
        privateFlags = privateFlags or if (on) ActivityInfo.PRIVATE_FLAG_ENABLE_ON_BACK_INVOKED_CALLBACK else ActivityInfo.PRIVATE_FLAG_DISABLE_ON_BACK_INVOKED_CALLBACK
      }
    }
  private val receivers = pkg.receivers.map { PackageParser.generateActivityInfo(it, FLAGS, state, 0).own() }
  private val services = pkg.services.map { PackageParser.generateServiceInfo(it, FLAGS, state, 0).own() }
  val providers: List<ProviderInfo> = pkg.providers.map { PackageParser.generateProviderInfo(it, FLAGS, state, 0).own() }

  /** The parser leaves the process out where the manifest names none. */
  private fun <T : ComponentInfo> T.own(): T = apply {
    applicationInfo = info
    processName = processName ?: info.processName
  }

  fun activity(c: ComponentName) = activities.find { it.name == c.className && on(it) }

  /** What the app turned on or off itself, by class, beside what its manifest says. */
  private val states = java.util.concurrent.ConcurrentHashMap<String, Int>()

  /** Whether an intent can reach it. */
  private fun on(c: ComponentInfo) = when (states[c.name] ?: PackageManager.COMPONENT_ENABLED_STATE_DEFAULT) {
    PackageManager.COMPONENT_ENABLED_STATE_DEFAULT -> c.enabled
    else -> states[c.name] == PackageManager.COMPONENT_ENABLED_STATE_ENABLED
  }

  private fun <T : ComponentInfo> named(all: List<T>, a: Array<out Any?>): T? =
    all.find { it.name == (a[0] as ComponentName).className && (on(it) || a[1] as Long and PackageManager.MATCH_DISABLED_COMPONENTS.toLong() != 0L) }

  /** Those of [infos] an intent names, or whose filters in [all] let it in: only the ones for everybody (`DEFAULT`) with [defaults]. */
  private fun <T : ComponentInfo> reached(intent: Intent, type: String?, all: List<PackageParser.Component<out PackageParser.IntentInfo>>, infos: List<T>, defaults: Boolean = false): List<T> {
    intent.component?.let { c -> return if (c.packageName == name) infos.filter { it.name == c.className && on(it) } else emptyList() }
    if (intent.`package` != null && intent.`package` != name) return emptyList()
    return all.filter { c -> c.intents.any { (!defaults || it.hasCategory(Intent.CATEGORY_DEFAULT)) && it.match(intent.action, type ?: intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0 } }
      .mapNotNull { c -> infos.find { it.name == c.className && on(it) } }
  }

  /** This app's activities an intent reaches: the one it names, or those with a filter for it. */
  fun resolve(intent: Intent, type: String?, defaults: Boolean = true): List<ActivityInfo> = reached(intent, type, pkg.activities, activities, defaults)

  /** The service of this app's an intent names or reaches. */
  fun service(intent: Intent): ServiceInfo? =
    if (intent.component == null && intent.`package` != name) null else reached(intent, null, pkg.services, services).firstOrNull()

  /** The receivers in the manifest a broadcast from this app reaches, with their priority: only one sent to the app itself reaches any. */
  fun receivers(intent: Intent, type: String?): List<Pair<ActivityInfo, Int>> {
    intent.component?.let { c -> return if (c.packageName == name) receivers.filter { it.name == c.className && on(it) }.map { it to 0 } else emptyList() }
    if (intent.`package` != name) return emptyList()
    return pkg.receivers.mapNotNull { r ->
      val met = r.intents.filter { it.match(intent.action, type ?: intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0 }
      receivers.find { it.name == r.info.name && on(it) }?.takeIf { met.isNotEmpty() }?.let { it to met.maxOf { f -> f.priority } }
    }
  }

  /** The activity a launcher's icon starts. */
  fun launcher(): String =
    checkNotNull(resolve(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), null, false).firstOrNull()) { "no launcher activity" }.name

  private fun resolved(a: Array<out Any?>) = resolve(a[0] as Intent, a[1] as String?, a[2] as Long and PackageManager.MATCH_DEFAULT_ONLY.toLong() != 0L).map { ResolveInfo().apply { activityInfo = it } }

  private fun serving(a: Array<out Any?>) = reached(a[0] as Intent, a[1] as String?, pkg.services, services).map { ResolveInfo().apply { serviceInfo = it } }

  private fun receiving(a: Array<out Any?>) = reached(a[0] as Intent, a[1] as String?, pkg.receivers, receivers).map { ResolveInfo().apply { activityInfo = it } }

  /** Whether an alarm may be exact: what Android asks of an app since 12, and since 13 only the user or a clock's own permission allows. */
  fun exactAlarms(): Boolean {
    val target = info.targetSdkVersion
    return target < 31 || if (target < 33) "android.permission.SCHEDULE_EXACT_ALARM" in requested else "android.permission.USE_EXACT_ALARM" in requested
  }

  /** The package manager's answers about this app. An unknown component is null: NameNotFoundException. */
  val answers: Map<String, Answer> =
    mapOf<String, Answer>(
      "getApplicationInfo" to { a -> if (a[0] == name) info else platform.application.takeIf { a[0] == Platform.NAME } },
      "getPackageInfo" to { a -> if (a[0] == name) packageInfo(a[1] as Long) else if (a[0] == Platform.NAME) platform.info(a[1] as Long) else null },
      "getActivityInfo" to { a -> named(activities, a) },
      "getReceiverInfo" to { a -> named(receivers, a) },
      "getServiceInfo" to { a -> named(services, a) },
      "getProviderInfo" to { a -> named(providers, a) },
      "getComponentEnabledSetting" to { a -> states[(a[0] as ComponentName).className] ?: PackageManager.COMPONENT_ENABLED_STATE_DEFAULT },
      "setComponentEnabledSetting" to { a -> states[(a[0] as ComponentName).className] = a[1] as Int; null },
      "queryIntentServices" to { a -> ParceledListSlice(serving(a)) },
      "resolveService" to { a -> serving(a).firstOrNull() },
      "queryIntentReceivers" to { a -> ParceledListSlice(receiving(a)) },
      // As one that `adb install` put there: no store did.
      "getInstallerPackageName" to { _ -> null },
      "getInstallSourceInfo" to { a -> if (a[0] == name) InstallSourceInfo("com.android.shell", null, null, null) else null },
      "getInstalledPackages" to { a -> ParceledListSlice(listOf(packageInfo(a[0] as Long), platform.info(a[0] as Long))) },
      "getInstalledApplications" to { _ -> ParceledListSlice(listOf(info, platform.application)) },
      "resolveContentProvider" to { a -> providers.find { a[0] in it.authority.orEmpty().split(';') } },
      "resolveIntent" to { a -> resolved(a).firstOrNull() },
      "queryIntentActivities" to { a -> ParceledListSlice(resolved(a)) },
      // Whose dialogs ask for permissions and roles.
      "getPermissionControllerPackageName" to { _ -> "com.google.android.permissioncontroller" },
      "getSdkSandboxPackageName" to { _ -> "com.android.sdksandbox" },
      "getPackagesForUid" to { _ -> arrayOf(name) },
      "getPackageUid" to { a -> if (a[0] == name) info.uid else if (a[0] == Platform.NAME) platform.application.uid else -1 },
      "checkSignatures" to { a -> if (a.take(2).any { it != name && it != Platform.NAME }) PackageManager.SIGNATURE_UNKNOWN_PACKAGE else if (a[0] == a[1]) PackageManager.SIGNATURE_MATCH else PackageManager.SIGNATURE_NO_MATCH },
      "hasSigningCertificate" to { a -> (if (a[0] == name) signers else platform.signers.takeIf { a[0] == Platform.NAME }).orEmpty().any { signedBy(it, a[1] as ByteArray, a[2] as Int) } },
      "hasSystemFeature" to { a -> a[0] in FEATURES && a[1] as Int <= 0 },
      "getSystemAvailableFeatures" to { _ -> ParceledListSlice(FEATURES.map { f -> android.content.pm.FeatureInfo().apply { name = f } }) },
    ) + allowed.packages + Properties(apks[0], name).answers

  private fun signedBy(signer: Signature, certificate: ByteArray, type: Int): Boolean {
    val own = signer.toByteArray()
    return certificate.contentEquals(if (type == PackageManager.CERT_INPUT_SHA256) java.security.MessageDigest.getInstance("SHA-256").digest(own) else own)
  }

  private fun packageInfo(flags: Long) =
    android.content.pm.PackageInfo().also {
      it.packageName = name
      it.applicationInfo = info
      it.versionName = pkg.mVersionName
      it.setLongVersionCode(pkg.longVersionCode)
      it.splitNames = pkg.splitNames
      it.splitRevisionCodes = pkg.splitRevisionCodes
      it.baseRevisionCode = pkg.baseRevisionCode
      it.activities = activities.toTypedArray()
      it.providers = providers.toTypedArray()
      it.services = services.toTypedArray()
      it.receivers = receivers.toTypedArray()
      it.signedBy(signers, flags)
      if (flags and PackageManager.GET_PERMISSIONS.toLong() != 0L) {
        it.permissions = permissions.values.toTypedArray()
        it.requestedPermissions = requested.toTypedArray()
        it.requestedPermissionsFlags = IntArray(requested.size) { i ->
          val granted = if (allowed.check(requested[i]) == 0) android.content.pm.PackageInfo.REQUESTED_PERMISSION_GRANTED else 0
          android.content.pm.PackageInfo.REQUESTED_PERMISSION_REQUIRED or granted
        }
      }
    }

  companion object {
    const val FLAGS = PackageManager.GET_META_DATA or PackageManager.GET_SHARED_LIBRARY_FILES
  }
}
