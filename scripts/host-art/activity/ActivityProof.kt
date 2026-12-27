// Starts one Activity of an APK on host ART, with no emulator and no system_server (simee#4487): the
// framework's own ActivityThread, LoadedApk, PhoneWindow and ViewRootImpl run, and in-process fakes
// answer the system services they ask, an activity stack and window layout included. Then does what each
// step says, and after each one writes what a person would see (a PNG) and what `observe` would read (a
// uiautomator XML dump). A proof, not an API.
//
//   ActivityProof <noop lib> <apk> <activity class> <out dir> [STEP]...
//
// A STEP is `--tap TEXT`, `--hold TEXT`, `--at X,Y`, `--swipe X1,Y1,X2,Y2,MS`, `--text TEXT`, `--back`, or `--serve`: from then
// on it reads steps from stdin, one a line without the dashes, and answers each with one line of JSON.
package simee.host

import android.app.Activity
import android.app.ActivityThread
import android.app.Application
import android.app.ActivityManager
import android.app.ContentProviderHolder
import android.app.IRequestFinishCallback
import android.app.ResultInfo
import android.app.servertransaction.PendingTransactionActions
import android.content.ComponentName
import android.content.IContentProvider
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.pm.ApplicationInfo
import android.content.pm.PackageManager
import android.content.pm.PackageParser
import android.content.pm.ParceledListSlice
import android.content.pm.ProviderInfo
import android.content.pm.ResolveInfo
import android.content.pm.pkg.FrameworkPackageUserState
import android.content.res.CompatibilityInfo
import android.content.res.Configuration
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Point
import android.graphics.Rect
import android.os.Binder
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.IInterface
import android.os.LocaleList
import android.os.Looper
import android.os.ServiceManager
import android.os.SystemClock
import android.os.SystemProperties
import android.view.Display
import android.view.DisplayInfo
import android.view.Gravity
import android.view.InputDevice
import android.view.InsetsSource
import android.view.InsetsState
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
import android.view.WindowInsets
import android.view.WindowManager
import android.view.WindowManagerGlobal
import android.view.WindowRelayoutResult
import android.view.accessibility.AccessibilityNodeInfo
import android.window.ActivityWindowInfo
import dalvik.system.DexFile
import java.io.File
import java.lang.reflect.Constructor
import java.lang.reflect.Executable
import java.lang.reflect.Method
import java.lang.reflect.Modifier
import java.lang.reflect.Proxy
import java.util.Locale

const val WIDTH = 1080
const val HEIGHT = 2400
const val DPI = 420
const val STATUS_BAR = 63

/** The natives nothing registered, found by the entry point ART gives one, and stubbed. */
object Natives {
  @JvmStatic external fun entry(artMethod: Long): Long

  @JvmStatic external fun stub(owner: Class<*>, name: String, signature: String, number: Int, pointer: Boolean): Boolean

  @JvmStatic private external fun calls(): IntArray

  private val stubbed = ArrayList<String>()

  /** The stubs that were called, and how often. */
  fun called(): Map<String, Int> = calls().let { n -> stubbed.withIndex().filter { n[it.index] > 0 }.associate { it.value to n[it.index] } }

  /** SystemClock's uptime on System.nanoTime()'s clock: a frame compares the two, and on a Mac they differ. */
  @JvmStatic external fun oneClock(systemClock: Class<*>): Boolean

  /** SystemProperties.find() finds nothing: layoutlib 15 ends the process there ("supported only on device"). */
  @JvmStatic external fun noHandles(systemProperties: Class<*>): Boolean

  /** An APK is always as it was when opened: layoutlib 15's own answer locks a mutex that isn't there. */
  @JvmStatic external fun unchangedApks(apkAssets: Class<*>): Boolean
  @JvmStatic external fun streamedAssets(apkAssets: Class<*>): Boolean

  /** VirtualRefBasePtr's two natives, for real. */
  @JvmStatic external fun strongRefs(pointer: Class<*>): Boolean

  /** Never defined: what an unregistered native's entry looks like. */
  @JvmStatic external fun missing()

  @dalvik.annotation.optimization.CriticalNative @JvmStatic external fun missingCritical()

  private val artMethod = Executable::class.java.getDeclaredField("artMethod").apply { isAccessible = true }

  private fun entryOf(m: Method) = entry(artMethod.getLong(m))

  private fun signature(m: Method) =
    m.parameterTypes.joinToString("", "(", ")") { descriptor(it) } + descriptor(m.returnType)

  private fun descriptor(c: Class<*>): String =
    when (c) {
      Void.TYPE -> "V"
      java.lang.Boolean.TYPE -> "Z"
      java.lang.Byte.TYPE -> "B"
      Character.TYPE -> "C"
      java.lang.Short.TYPE -> "S"
      Integer.TYPE -> "I"
      java.lang.Long.TYPE -> "J"
      java.lang.Float.TYPE -> "F"
      java.lang.Double.TYPE -> "D"
      else -> if (c.isArray) c.name.replace('.', '/') else "L${c.name.replace('.', '/')};"
    }

  /**
   * Stubs what is missing in the boot jars; how many, and the list for the report. A long answered is a pointer to a
   * function that does nothing, but in android.net, where it is a network's handle: 0, no network.
   */
  fun stubMissing(report: File): Int {
    val none = setOf("missing", "missingCritical").map { entryOf(Natives::class.java.getDeclaredMethod(it)) }.toSet()
    val jars = System.getProperty("java.boot.class.path").orEmpty().split(':').filter { "com.android.art" !in it && "i18n" !in it && "conscrypt" !in it }
    for (jar in jars) {
      val dex = try { @Suppress("DEPRECATION") DexFile(jar) } catch (e: Exception) { continue }
      for (name in dex.entries()) {
        val c = try { Class.forName(name, false, null) } catch (t: Throwable) { continue }
        val methods = try { c.declaredMethods } catch (t: Throwable) { continue }
        for (m in methods) {
          if (Modifier.isNative(m.modifiers) && entryOf(m) in none && stub(c, m.name, signature(m), stubbed.size, !name.startsWith("android.net."))) stubbed += "$name ${m.name}"
        }
      }
    }
    report.writeText(stubbed.joinToString("\n", postfix = "\n"))
    return stubbed.size
  }
}

/** Reflection for the framework's private and package-private members. */
fun Any.get(field: String): Any? = field(javaClass, field).get(this)

fun Any.set(field: String, value: Any?) = field(javaClass, field).set(this, value)

fun field(c: Class<*>, name: String): java.lang.reflect.Field =
  generateSequence<Class<*>>(c) { it.superclass }.firstNotNullOf { k -> k.declaredFields.firstOrNull { it.name == name } }.apply { isAccessible = true }

fun method(c: Class<*>, name: String, args: Int): Method =
  generateSequence<Class<*>>(c) { it.superclass }
    .firstNotNullOf { k -> k.declaredMethods.firstOrNull { it.name == name && it.parameterCount == args } }
    .apply { isAccessible = true }

/** Calls, and throws what the callee threw. */
fun Method.on(receiver: Any?, vararg args: Any?): Any? =
  try {
    invoke(receiver, *args)
  } catch (e: java.lang.reflect.InvocationTargetException) {
    throw e.targetException
  }

/** One call a fake answers; the arguments, in order. */
typealias Answer = (Array<out Any?>) -> Any?

/** A system service in this process: any AIDL interface asked of it answers defaults, but for [answers]. */
class Fake(private val answers: Map<String, Answer>) : Binder() {
  private val made = HashMap<String, IInterface>()

  override fun queryLocalInterface(descriptor: String): IInterface? =
    synchronized(made) {
      made.getOrPut(descriptor) {
        val c = try { Class.forName(descriptor) } catch (e: ClassNotFoundException) { return null }
        implement(c, answers)
      }
    }

  fun implement(c: Class<*>, answers: Map<String, Answer>): IInterface =
    Proxy.newProxyInstance(c.classLoader ?: Fake::class.java.classLoader, arrayOf(c)) { self, m, args ->
      val a = args ?: emptyArray<Any?>()
      when {
        m.name == "asBinder" && a.isEmpty() -> this
        m.declaringClass == Any::class.java ->
          when (m.name) {
            "equals" -> self === a[0]
            "hashCode" -> System.identityHashCode(self)
            else -> "Fake ${c.name}"
          }
        m.name in answers -> answers.getValue(m.name)(a)
        else -> {
          if (log.add("${c.name}.${m.name}")) Unit
          default(m.returnType)
        }
      }
    } as IInterface

  companion object {
    /** Calls answered with a default: what a next step may have to fake for real. */
    val log = java.util.TreeSet<String>().let { java.util.Collections.synchronizedSet(it) }

    /** API 36's answer for a service there isn't one of. */
    private fun noService(t: Class<*>): Any? {
      val none = Class.forName("android.os.ServiceWithMetadata").getDeclaredConstructor().newInstance()
      return method(t, "serviceWithMetadata", 1).on(null, none)
    }

    fun default(t: Class<*>): Any? =
      when {
        t == Void.TYPE -> null
        t == java.lang.Boolean.TYPE -> false
        t == Integer.TYPE -> 0
        t == java.lang.Long.TYPE -> 0L
        t == java.lang.Float.TYPE -> 0f
        t == java.lang.Double.TYPE -> 0.0
        t == java.lang.Byte.TYPE -> 0.toByte()
        t == List::class.java -> ArrayList<Any?>()
        t == Map::class.java -> HashMap<Any?, Any?>()
        t == ParceledListSlice::class.java -> ParceledListSlice.emptyList<android.os.Parcelable>()
        t == Bundle::class.java -> Bundle()
        t == IBinder::class.java -> Fake(emptyMap())
        t == LocaleList::class.java -> LocaleList.getEmptyLocaleList()
        t.name.endsWith("SafeList") -> method(t, "empty", 0).on(null)
        t.name == "android.os.Service" -> noService(t)
        t.name == "android.view.inputmethod.ImeTracker\$Token" ->
          t.declaredConstructors.first { it.parameterCount == 2 }.apply { isAccessible = true }.newInstance(Binder(), "host")
        t.isArray -> java.lang.reflect.Array.newInstance(t.componentType, 0)
        IInterface::class.java.isAssignableFrom(t) && t.isInterface -> Fake(emptyMap()).let { it.implement(t, emptyMap()) }
        else -> null
      }
  }
}

/** The installed app, as the package manager would describe it, from its own manifest. */
class App(apk: File, data: File) {
  private val pkg = PackageParser().parsePackage(apk, 0)
  private val state = FrameworkPackageUserState.DEFAULT
  val info: ApplicationInfo =
    PackageParser.generateApplicationInfo(pkg, FLAGS, state, 0).apply {
      sourceDir = apk.path
      publicSourceDir = apk.path
      dataDir = data.path
      credentialProtectedDataDir = data.path
      deviceProtectedDataDir = data.path
      nativeLibraryDir = File(data, "lib").path
      uid = android.os.Process.myUid()
      processName = processName ?: packageName
      flags = flags or ApplicationInfo.FLAG_INSTALLED
    }
  val name: String = pkg.packageName
  private val activities = pkg.activities.map { PackageParser.generateActivityInfo(it, FLAGS, state, 0).own() }
  private val receivers = pkg.receivers.map { PackageParser.generateActivityInfo(it, FLAGS, state, 0).own() }
  private val services = pkg.services.map { PackageParser.generateServiceInfo(it, FLAGS, state, 0).own() }
  val providers: List<ProviderInfo> = pkg.providers.map { PackageParser.generateProviderInfo(it, FLAGS, state, 0).own() }

  private fun <T : android.content.pm.ComponentInfo> T.own(): T = apply { applicationInfo = info }

  fun activity(c: ComponentName) = activities.find { it.name == c.className }

  /** This app's activities an intent reaches: the one it names, or those with a filter for it. */
  fun resolve(intent: Intent, type: String?): List<ActivityInfo> {
    intent.component?.let { return if (it.packageName == name) listOfNotNull(activity(it)) else emptyList() }
    if (intent.`package` != null && intent.`package` != name) return emptyList()
    return pkg.activities.filter { a -> a.intents.any { it.match(intent.action, type ?: intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0 } }
      .mapNotNull { a -> activities.find { it.name == a.info.name } }
  }

  /** The service of this app's an intent names or reaches. */
  fun service(intent: Intent): android.content.pm.ServiceInfo? {
    intent.component?.let { c -> return if (c.packageName == name) services.find { it.name == c.className } else null }
    if (intent.`package` != name) return null
    return pkg.services.firstOrNull { s -> s.intents.any { it.match(intent.action, intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0 } }?.let { s -> services.find { it.name == s.info.name } }
  }

  /** The receivers in the manifest a broadcast from this app reaches: only one sent to the app itself reaches any. */
  fun receivers(intent: Intent): List<ActivityInfo> {
    intent.component?.let { c -> return if (c.packageName == name) receivers.filter { it.name == c.className } else emptyList() }
    if (intent.`package` != name) return emptyList()
    return pkg.receivers.filter { r -> r.intents.any { it.match(intent.action, intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0 } }.mapNotNull { r -> receivers.find { it.name == r.info.name } }
  }

  /** The activity a launcher's icon starts. */
  fun launcher(): String =
    checkNotNull(resolve(Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER), null).firstOrNull()) { "no launcher activity" }.name

  private fun resolved(a: Array<out Any?>) = resolve(a[0] as Intent, a[1] as String?).map { ResolveInfo().apply { activityInfo = it } }

  /** The package manager's answers about this app. An unknown component is null: NameNotFoundException. */
  val answers: Map<String, Answer> =
    mapOf(
      "getApplicationInfo" to { a -> info.takeIf { a[0] == name } },
      "getPackageInfo" to { a -> if (a[0] == name) packageInfo() else null },
      "getActivityInfo" to { a -> activity(a[0] as ComponentName) },
      "getReceiverInfo" to { a -> receivers.find { it.name == (a[0] as ComponentName).className } },
      "getServiceInfo" to { a -> services.find { it.name == (a[0] as ComponentName).className } },
      "getProviderInfo" to { a -> providers.find { it.name == (a[0] as ComponentName).className } },
      "resolveIntent" to { a -> resolved(a).firstOrNull() },
      "queryIntentActivities" to { a -> ParceledListSlice(resolved(a)) },
      "getPackagesForUid" to { _ -> arrayOf(name) },
      "getPackageUid" to { _ -> info.uid },
      "hasSystemFeature" to { a -> a[0] == PackageManager.FEATURE_TOUCHSCREEN },
    )

  private fun packageInfo() =
    android.content.pm.PackageInfo().also {
      it.packageName = name
      it.applicationInfo = info
      it.versionName = pkg.mVersionName
      it.setLongVersionCode(pkg.longVersionCode)
      it.activities = activities.toTypedArray()
      it.providers = providers.toTypedArray()
      it.services = services.toTypedArray()
      it.receivers = receivers.toTypedArray()
    }

  companion object {
    const val FLAGS = PackageManager.GET_META_DATA or PackageManager.GET_SHARED_LIBRARY_FILES
  }
}

private val requests = java.util.concurrent.atomic.AtomicInteger()

/** The one volume a phone has: its emulated shared storage, in a folder of the run's. */
private fun sharedStorage(at: File): android.os.storage.StorageVolume {
  at.mkdirs()
  val make = android.os.storage.StorageVolume::class.java.declaredConstructors.first { it.parameterCount > 8 }.apply { isAccessible = true }
  var strings = 0
  var files = 0
  var flags = 0
  return make.newInstance(*make.parameterTypes.map { t ->
    when (t) {
      String::class.java -> listOf("emulated;0", "Internal storage", null, "mounted")[strings++]
      File::class.java -> at.also { files++ }
      java.lang.Boolean.TYPE -> flags++.let { it == 0 || it == 2 } // Primary and emulated.
      java.lang.Long.TYPE -> 0L
      android.os.UserHandle::class.java -> android.os.Process.myUserHandle()
      else -> null
    }
  }.toTypedArray()) as android.os.storage.StorageVolume
}

/** No network, as an app sees a phone in flight mode: no name resolves, no address is reachable. */
private class Offline(os: libcore.io.Os) : libcore.io.ForwardingOs(os) {
  override fun android_getaddrinfo(node: String?, hints: android.system.StructAddrinfo?, netId: Int): Array<java.net.InetAddress> =
    throw android.system.GaiException("android_getaddrinfo", android.system.OsConstants.EAI_NODATA)

  override fun connect(fd: java.io.FileDescriptor?, address: java.net.InetAddress?, port: Int) =
    throw android.system.ErrnoException("connect", android.system.OsConstants.ENETUNREACH)
}

private fun service() =
  android.accessibilityservice.AccessibilityServiceInfo().apply {
    eventTypes = -1
    feedbackType = android.accessibilityservice.AccessibilityServiceInfo.FEEDBACK_GENERIC
  }

/** The services an app's process asks while it starts and draws. Any other answers defaults. */
fun services(app: App, config: Configuration, stack: Stack): Map<String, Map<String, Answer>> {
  val screen = Rect(0, 0, WIDTH, HEIGHT)
  val mode = Display.Mode(1, WIDTH, HEIGHT, 60f)
  val display =
    DisplayInfo().apply {
      displayId = Display.DEFAULT_DISPLAY
      type = Display.TYPE_INTERNAL
      name = "Host ART"
      uniqueId = "local:0"
      appWidth = WIDTH
      appHeight = HEIGHT
      smallestNominalAppWidth = WIDTH
      smallestNominalAppHeight = WIDTH
      largestNominalAppWidth = HEIGHT
      largestNominalAppHeight = HEIGHT
      logicalWidth = WIDTH
      logicalHeight = HEIGHT
      logicalDensityDpi = DPI
      physicalXDpi = DPI.toFloat()
      physicalYDpi = DPI.toFloat()
      modeId = 1
      defaultModeId = 1
      renderFrameRate = 60f
      supportedModes = arrayOf(mode)
      appsSupportedModes = arrayOf(mode)
      state = Display.STATE_ON
      committedState = Display.STATE_ON
    }
  val windows = Windows(screen)
  val session: Map<String, Answer> =
    mapOf(
      "addToDisplayAsUser" to { a -> windows.add(a[0], a[1] as WindowManager.LayoutParams); bars(a[7] as InsetsState); WindowManagerGlobal.ADD_FLAG_IN_TOUCH_MODE or WindowManagerGlobal.ADD_FLAG_APP_VISIBLE },
      "relayout" to { a ->
        val out = a.last() as WindowRelayoutResult
        out.frames.frame.set(windows.lay(a[0], a[1] as WindowManager.LayoutParams?, a[2] as Int, a[3] as Int))
        for (r in listOf(out.frames.displayFrame, out.frames.parentFrame)) r.set(screen)
        bars(out.insetsState)
        out.mergedConfiguration.setConfiguration(config, config)
        0
      },
    )
  val provider = mapOf<String, Answer>("call" to { _ -> Bundle() })
  return mapOf(
    "package" to app.answers,
    "activity" to
      mapOf<String, Answer>(
        "getContentProvider" to { a ->
          val authority = a[2] as String
          val info = ProviderInfo().apply { this.authority = authority; name = authority; packageName = "android"; applicationInfo = app.info; exported = true }
          ContentProviderHolder(info).apply {
            this.provider = Fake(provider).implement(IContentProvider::class.java, provider) as Any as IContentProvider
            noReleaseNeeded = true
          }
        },
      ) + Running(app, stack).answers,
    "activity_task" to stack.answers,
    // No network, and none to come: a request is taken, and never fulfilled.
    "connectivity" to listOf("requestNetwork", "listenForNetwork", "pendingRequestForNetwork", "getDefaultRequest").associateWith { _ -> { a: Array<out Any?> ->
      val wanted = a.firstNotNullOfOrNull { it as? android.net.NetworkCapabilities } ?: android.net.NetworkCapabilities()
      val kind = Class.forName("android.net.NetworkRequest\$Type")
      android.net.NetworkRequest::class.java.declaredConstructors.first { it.parameterCount == 4 }.apply { isAccessible = true }
        .newInstance(wanted, -1, requests.incrementAndGet(), field(kind, "LISTEN").get(null))
    } },
    "mount" to mapOf("getVolumeList" to { _ -> arrayOf(sharedStorage(File(app.info.dataDir).resolveSibling("sdcard"))) }),
    // An accessibility service is on, as simee's is on a device: Compose keeps its nodes current only then.
    "accessibility" to mapOf(
      "addClient" to { _ -> 1L },
      "getEnabledAccessibilityServiceList" to { _ -> listOf(service()) },
      "getInstalledAccessibilityServiceList" to { _ -> ParceledListSlice(listOf(service())) },
      "getRecommendedTimeoutMillis" to { _ -> 0L },
    ),
    // The one input device a phone always has: the virtual keyboard, with no characters of its own.
    "input" to mapOf(
      "getInputDeviceIds" to { _ -> intArrayOf(android.view.KeyCharacterMap.VIRTUAL_KEYBOARD) },
      "getInputDevice" to { a ->
        val make = Class.forName("android.view.InputDevice\$Builder")
        val b = make.getDeclaredConstructor().newInstance()
        method(make, "setId", 1).on(b, a[0])
        method(make, "setSources", 1).on(b, InputDevice.SOURCE_KEYBOARD)
        method(make, "setKeyCharacterMap", 1).on(b, method(android.view.KeyCharacterMap::class.java, "obtainEmptyMap", 1).on(null, a[0]))
        method(make, "build", 0).on(b)
      },
    ),
    "user" to mapOf("isUserUnlockingOrUnlocked" to { _ -> true }, "isUserUnlocked" to { _ -> true }, "isUserRunning" to { _ -> true }),
    "display" to
      mapOf(
        "getDisplayInfo" to { _ -> DisplayInfo(display) },
        "getDisplayIds" to { _ -> intArrayOf(Display.DEFAULT_DISPLAY) },
        "getOverlaySupport" to
          { _ ->
            val made = Class.forName("android.hardware.OverlayProperties").declaredConstructors.first { it.parameterTypes.contentEquals(arrayOf(java.lang.Long.TYPE)) }
            made.apply { isAccessible = true }.newInstance(0L)
          },
        "getStableDisplaySize" to { _ -> Point(WIDTH, HEIGHT) },
      ),
    "window" to
      mapOf(
        "openSession" to { _ -> Fake(session).implement(android.view.IWindowSession::class.java, session) },
        "getCurrentAnimatorScale" to { _ -> 1f },
        "getInitialDisplayDensity" to { _ -> DPI },
        "getBaseDisplayDensity" to { _ -> DPI },
      ),
  )
}

/** The app's own services and broadcasts, as an ActivityManager runs them, all in the app's one process. */
class Running(private val app: App, private val stack: Stack) {
  private class Service(val info: android.content.pm.ServiceInfo) {
    val token = Binder()
    var started = false
    var last = 0
    var bound = false
    var binder: IBinder? = null
    val clients = ArrayList<android.app.IServiceConnection>()
  }

  private val services = LinkedHashMap<String, Service>()
  private val listening = ArrayList<Pair<android.content.IIntentReceiver, android.content.IntentFilter>>()
  private val process: android.app.IApplicationThread get() = method(ActivityThread::class.java, "getApplicationThread", 0).on(stack.thread) as android.app.IApplicationThread
  private val asIs = android.content.res.CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO

  /** One foreground process state for everything: nothing here is ever in the background. */
  private val state = android.app.ActivityManager.PROCESS_STATE_TOP

  private fun created(intent: Intent): Service? {
    val info = app.service(intent) ?: return null
    return services.getOrPut(info.name) { Service(info).also { process.scheduleCreateService(it.token, info, asIs, state) } }
  }

  private fun name(s: Service) = ComponentName(app.name, s.info.name)

  private fun stopIfIdle(s: Service) {
    if (s.started || s.clients.isNotEmpty() || services.remove(s.info.name) == null) return
    process.scheduleStopService(s.token)
  }

  private fun client(c: Any?) = (c as android.app.IServiceConnection).asBinder()

  @Synchronized private fun start(intent: Intent): ComponentName? {
    val s = created(intent) ?: return null
    s.started = true
    process.scheduleServiceArgs(s.token, ParceledListSlice(listOf(android.app.ServiceStartArgs(false, ++s.last, 0, intent))))
    return name(s)
  }

  @Synchronized private fun bind(intent: Intent, c: android.app.IServiceConnection): Int {
    val s = created(intent) ?: return 0
    s.clients += c
    val b = s.binder
    if (b != null) c.connected(name(s), b, false)
    else if (!s.bound) process.scheduleBindService(s.token, intent, false, state, 0L).also { s.bound = true }
    return 1
  }

  @Synchronized private fun unbind(c: Any?): Boolean {
    for (s in services.values.toList()) if (s.clients.removeAll { it.asBinder() === client(c) }) stopIfIdle(s)
    return true
  }

  @Synchronized private fun publish(token: Any?, binder: IBinder?) {
    val s = services.values.find { it.token === token } ?: return
    s.binder = binder
    s.clients.forEach { it.connected(name(s), binder, false) }
  }

  @Synchronized private fun stop(s: Service?, startId: Int): Boolean {
    if (s == null || startId >= 0 && startId != s.last) return false
    s.started = false
    stopIfIdle(s)
    return true
  }

  @Synchronized private fun send(intent: Intent, type: String?, then: android.content.IIntentReceiver?): Int {
    val mine = app.receivers(intent)
    val open = if (intent.component != null || intent.`package`.let { it != null && it != app.name }) emptyList() else
      listening.filter { it.second.match(intent.action, type ?: intent.type, intent.scheme, intent.data, intent.categories, "host") >= 0 }
    for ((r, _) in open) r.performReceive(Intent(intent), Activity.RESULT_OK, null, null, false, false, 0)
    for (r in mine) process.scheduleReceiver(Intent(intent).setComponent(ComponentName(app.name, r.name)), r, asIs, Activity.RESULT_OK, null, null, false, true, 0, state, app.info.uid, app.name)
    if (mine.isEmpty() && open.isEmpty()) Fake.log.add("broadcast to nobody: ${intent.action}")
    then?.performReceive(intent, Activity.RESULT_OK, null, null, true, false, 0)
    return 0
  }

  private fun outside(what: String, intent: Intent) = "$what outside the app: ${intent.component?.flattenToShortString() ?: intent.action}".let { Fake.log.add(it) }

  val answers: Map<String, Answer> =
    mapOf(
      "startService" to { a -> start(a[1] as Intent) ?: run { outside("service", a[1] as Intent); null } },
      "stopService" to { a -> if (stop(app.service(a[1] as Intent)?.let { services[it.name] }, -1)) 1 else 0 },
      "stopServiceToken" to { a -> stop(services.values.find { it.token === a[1] }, a[2] as Int) },
      "bindServiceInstance" to { a -> bind(a[2] as Intent, a[4] as android.app.IServiceConnection).also { if (it == 0) outside("service", a[2] as Intent) } },
      "unbindService" to { a -> unbind(a[0]) },
      "publishService" to { a -> publish(a[0], a[2] as IBinder?) },
      "registerReceiverWithFeature" to { a -> synchronized(this) { (a[4] as android.content.IIntentReceiver?)?.let { listening += it to a[5] as android.content.IntentFilter } }; null },
      "unregisterReceiver" to { a -> synchronized(this) { listening.removeAll { it.first === a[0] } }; null },
      "broadcastIntentWithFeature" to { a -> send(a[2] as Intent, a[3] as String?, a[4] as android.content.IIntentReceiver?) },
    )
}

/** The heights of a phone's system bars, with three buttons: what the stock image has at this size. */
const val TOP_BAR = 63
const val NAVIGATION_BAR = 126

/** Says where the system bars are. Nothing draws them: they are not the app's. */
fun bars(state: InsetsState) {
  state.setDisplayFrame(Rect(0, 0, WIDTH, HEIGHT))
  val top = Rect(0, 0, WIDTH, TOP_BAR)
  val bottom = Rect(0, HEIGHT - NAVIGATION_BAR, WIDTH, HEIGHT)
  fun bar(n: Int, type: Int, at: Rect) = state.getOrCreateSource(InsetsSource.createId(null, n, type), type).setFrame(at).setVisible(true)
  bar(0, WindowInsets.Type.statusBars(), top)
  bar(0, WindowInsets.Type.navigationBars(), bottom)
  for (type in listOf(WindowInsets.Type.mandatorySystemGestures(), WindowInsets.Type.tappableElement())) {
    bar(0, type, top)
    bar(1, type, bottom)
  }
}

/** Where each window is: what the window manager's layout gives an app's own windows. */
class Windows(private val screen: Rect) {
  private class Window(val attrs: WindowManager.LayoutParams) { val frame = Rect() }

  private val all = HashMap<IBinder, Window>()

  private fun key(client: Any?) = (client as IInterface).asBinder()

  fun add(client: Any?, attrs: WindowManager.LayoutParams) {
    all[key(client)] = Window(WindowManager.LayoutParams().apply { copyFrom(attrs) })
  }

  /** [attrs] is null when they are as they were. */
  fun lay(client: Any?, attrs: WindowManager.LayoutParams?, w: Int, h: Int): Rect {
    val it = all.getOrPut(key(client)) { Window(WindowManager.LayoutParams()) }
    if (attrs != null) it.attrs.copyFrom(attrs)
    val a = it.attrs
    // A panel is placed in the window it is attached to; any other in the screen.
    val sub = a.type in WindowManager.LayoutParams.FIRST_SUB_WINDOW..WindowManager.LayoutParams.LAST_SUB_WINDOW
    val within = if (sub) all[a.token]?.frame ?: screen else Rect(screen)
    if (!sub && a.fitInsetsTypes and WindowInsets.Type.statusBars() != 0) within.top += TOP_BAR
    if (!sub && a.fitInsetsTypes and WindowInsets.Type.navigationBars() != 0) within.bottom -= NAVIGATION_BAR
    val width = if (a.width == WindowManager.LayoutParams.MATCH_PARENT) within.width() else w
    val height = if (a.height == WindowManager.LayoutParams.MATCH_PARENT) within.height() else h
    Gravity.apply(a.gravity, width, height, within, a.x, a.y, it.frame)
    // Kept on the screen, unless it asks not to be.
    if (a.flags and WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS == 0) Gravity.applyDisplay(a.gravity, screen, it.frame)
    return it.frame
  }
}

/** The app's activities, as an ActivityTaskManager with one task keeps them. */
class Stack(private val app: App, private val config: Configuration) {
  private class Entry(val token: IBinder, val record: Any, val info: ActivityInfo, val resultTo: IBinder?, val who: String?, val request: Int, val caller: ComponentName?) {
    var result = Activity.RESULT_CANCELED
    var data: Intent? = null
    var finishing = false
    var stopped = false
  }

  private val entries = ArrayList<Entry>()
  lateinit var thread: ActivityThread

  /** The last activity went away: a device would show its home screen. */
  var home = false
    private set

  private val main = Handler(Looper.getMainLooper())

  private fun of(token: Any?) = entries.find { it.token === token }

  private val top get() = entries.lastOrNull { !it.finishing }

  val names: List<String> get() = entries.map { it.info.name }

  private fun act(name: String, args: Int, vararg a: Any?) = method(ActivityThread::class.java, name, args).on(thread, *a)

  private val client: Map<String, Answer> =
    mapOf(
      "finishActivity" to { a -> finish(a[0], a[1] as Int, a[2] as Intent?) },
      "finishActivityAffinity" to { _ -> entries.reversed().forEach { finish(it.token, Activity.RESULT_CANCELED, null) }; true },
      "isTopOfTask" to { a -> top?.token === a[0] },
      "getTaskForActivity" to { a -> if (a[1] as Boolean && entries.firstOrNull()?.token !== a[0]) -1 else 1 },
      "getTaskConfiguration" to { _ -> config },
      "getCallingActivity" to { a -> of(a[0])?.caller },
      "getCallingPackage" to { a -> of(a[0])?.caller?.packageName },
      "getLaunchedFromPackage" to { _ -> app.name },
      "getLaunchedFromUid" to { _ -> app.info.uid },
      // Only a task's root asks: back on it goes home and keeps the activity, as a device does for a launcher's.
      "onBackPressed" to { a -> if (entries.size > 1) (a[1] as IRequestFinishCallback).requestFinish() else home = true; null },
      "moveActivityTaskToBack" to { _ -> home = true; true },
    )

  val answers: Map<String, Answer> =
    mapOf(
      "getActivityClientController" to { _ -> Fake(client).let { it.implement(android.app.IActivityClientController::class.java, client) } },
      "startActivity" to { a -> start(a[3] as Intent, a[4] as String?, a[5] as IBinder?, a[6] as String?, a[7] as Int) },
      "startActivities" to { a -> (a[3] as Array<*>).map { start(it as Intent, null, a[5] as IBinder?, null, -1) }.min() },
    )

  /** From the app: resolved now, for its answer, and started once the app's own message is over. */
  private fun start(asked: Intent, type: String?, resultTo: IBinder?, who: String?, request: Int): Int {
    if (asked.action == "android.content.pm.action.REQUEST_PERMISSIONS") {
      // Every permission is granted, so the answer comes without a dialog.
      val names = asked.getStringArrayExtra("android.content.pm.extra.REQUEST_PERMISSIONS_NAMES").orEmpty()
      val granted = Intent(asked.action).putExtra("android.content.pm.extra.REQUEST_PERMISSIONS_NAMES", names).putExtra("android.content.pm.extra.REQUEST_PERMISSIONS_RESULTS", IntArray(names.size))
      main.post { of(resultTo)?.let { deliver(it, who, request, Activity.RESULT_OK, granted) } }
      return ActivityManager.START_SUCCESS
    }
    // There is no share sheet: a chooser goes to the app's own match, when it has one.
    @Suppress("DEPRECATION") val intent = if (asked.action == Intent.ACTION_CHOOSER) asked.getParcelableExtra<Intent>(Intent.EXTRA_INTENT) ?: asked else asked
    val info = app.resolve(intent, type).firstOrNull()
    if (info == null) {
      println("nothing to start for $asked")
      return if (asked.component != null) ActivityManager.START_CLASS_NOT_FOUND else ActivityManager.START_INTENT_NOT_RESOLVED
    }
    val own = Intent(intent).setComponent(ComponentName(info.packageName, info.name))
    val t = top
    val single = info.launchMode != ActivityInfo.LAUNCH_MULTIPLE || own.flags and Intent.FLAG_ACTIVITY_SINGLE_TOP != 0
    if (single && t != null && t.info.name == info.name) {
      main.post { act("handlePauseActivity", 6, t.record, false, false, false, null, "host"); newIntent(t, own); act("handleResumeActivity", 5, t.record, false, false, false, "host") }
      return ActivityManager.START_DELIVERED_TO_TOP
    }
    main.post { launch(info, own, resultTo, who, request) }
    return ActivityManager.START_SUCCESS
  }

  private fun newIntent(e: Entry, intent: Intent) =
    act("handleNewIntent", 2, e.record, listOf(com.android.internal.content.ReferrerIntent(intent, app.name)))

  /** What an ActivityTaskManager's launch and resume transaction does. */
  fun launch(asked: ActivityInfo, intent: Intent, resultTo: IBinder? = null, who: String? = null, request: Int = -1): Activity {
    val under = top
    if (under != null) act("handlePauseActivity", 6, under.record, false, true, false, null, "host")
    // Each window is drawn on its own by OffScreen: there is no surface for the app's own renderer.
    val info = ActivityInfo(asked).apply { flags = flags and ActivityInfo.FLAG_HARDWARE_ACCELERATED.inv() }
    val token = Binder()
    val window = ActivityWindowInfo().apply { set(false, Rect(0, 0, WIDTH, HEIGHT), Rect(0, 0, WIDTH, HEIGHT)) }
    val make = Class.forName("android.app.ActivityThread\$ActivityClientRecord").declaredConstructors.first { it.parameterCount == 21 }.apply { isAccessible = true }
    val r =
      make.newInstance(
        token, intent, 0, info, Configuration(config), null, null, null, null, null, null, null, true, null,
        thread, Binder(), Binder(), false, Binder(), null, window,
      )
    val e = Entry(token, r, info, resultTo.takeIf { request >= 0 }, who, request, of(resultTo)?.takeIf { request >= 0 }?.let { ComponentName(app.name, it.info.name) })
    entries += e
    home = false
    val actions = PendingTransactionActions()
    val activity = act("handleLaunchActivity", 4, r, actions, 0, null) as Activity
    if (e.finishing) return activity // It finished itself in onCreate: gone() is posted.
    act("handleStartActivity", 3, r, actions, null)
    act("handleResumeActivity", 5, r, true, true, false, "host")
    val covers = !ActivityInfo.isTranslucentOrFloating(activity.window.windowStyle)
    if (under != null && covers) stop(under)
    return activity
  }

  private fun stop(e: Entry) {
    if (e.stopped || e !in entries) return
    e.stopped = true
    act("handleStopActivity", 4, e.record, PendingTransactionActions(), false, "host")
  }

  private fun finish(token: Any?, code: Int, data: Intent?): Boolean {
    val e = of(token) ?: return false
    if (e.finishing) return true
    e.finishing = true
    e.result = code
    e.data = data
    main.post { gone(e) }
    return true
  }

  private fun gone(e: Entry) {
    val shown = entries.last() === e
    if (shown && !e.stopped) act("handlePauseActivity", 6, e.record, true, false, false, null, "host")
    entries -= e
    of(e.resultTo)?.let { deliver(it, e.who, e.request, e.result, e.data, resume = false) }
    val next = top
    if (shown && next != null) {
      if (next.stopped) act("performRestartActivity", 2, next.record, true)
      next.stopped = false
      act("handleResumeActivity", 5, next.record, true, false, false, "host")
    }
    if (next == null) home = true
    act("handleDestroyActivity", 4, e.record, true, false, "host")
  }

  private fun deliver(to: Entry, who: String?, request: Int, code: Int, data: Intent?, resume: Boolean = true) {
    if (resume) act("handlePauseActivity", 6, to.record, false, false, false, null, "host")
    act("handleSendResult", 3, to.record, listOf(ResultInfo(who, request, code, data)), "host")
    if (resume) act("handleResumeActivity", 5, to.record, false, false, false, "host")
  }
}

/** ServiceManager's cache, holding a fake for every name but the ones an app can do without. */
class FakeServices : HashMap<String, IBinder>() {
  /** Set once the app is known: reading its manifest asks services already. */
  var answers: Map<String, Map<String, Answer>> = emptyMap()
    set(value) {
      field = value
      clear()
    }

  private val absent = setOf("content_capture", "autofill", "network_watchlist")

  override fun get(key: String): IBinder? = if (key in absent) null else super.get(key) ?: Fake(answers[key].orEmpty()).also { put(key, it) }
}

private val loopOnce = method(Looper::class.java, "loopOnce", 3)

/** Runs the main Looper for [ms]. */
fun pump(ms: Long) {
  var over = false
  Handler(Looper.getMainLooper()).postDelayed({ over = true }, ms)
  val once = loopOnce
  while (!over) check(once.on(null, Looper.myLooper(), Binder.clearCallingIdentity(), 0) as Boolean) { "the main Looper quit" }
}

/** The window's nodes as uiautomator dumps them, from the same AccessibilityNodeInfo a device gives. */
class Dump(root: View) {
  private val views = HashMap<Int, View>()
  private val out = StringBuilder("<?xml version='1.0' encoding='UTF-8' standalone='yes' ?><hierarchy rotation=\"0\">")
  val nodes = ArrayList<Pair<String, Rect>>()

  init {
    index(root)
    write(root.createAccessibilityNodeInfo(), 0)
    out.append("</hierarchy>")
  }

  private fun index(v: View) {
    views[method(View::class.java, "getAccessibilityViewId", 0).on(v) as Int] = v
    if (v is ViewGroup) for (i in 0 until v.childCount) index(v.getChildAt(i))
  }

  private fun node(id: Long): AccessibilityNodeInfo? {
    val view = views[AccessibilityNodeInfo.getAccessibilityViewId(id)] ?: return null
    val virtual = AccessibilityNodeInfo.getVirtualDescendantId(id)
    val provider = view.accessibilityNodeProvider
    return if (provider != null) provider.createAccessibilityNodeInfo(virtual) else view.createAccessibilityNodeInfo()
  }

  private fun write(n: AccessibilityNodeInfo, index: Int) {
    val b = Rect().also { n.getBoundsInScreen(it) }
    val text = n.text?.toString().orEmpty()
    val description = n.contentDescription?.toString().orEmpty()
    nodes += text.ifEmpty { description } to b
    out.append("<node index=\"$index\"")
    fun attr(k: String, v: Any?) = out.append(" $k=\"${escape(v?.toString().orEmpty())}\"")
    attr("text", text)
    attr("resource-id", n.viewIdResourceName)
    attr("class", n.className)
    attr("package", n.packageName)
    attr("content-desc", description)
    attr("checkable", n.isCheckable)
    @Suppress("DEPRECATION") attr("checked", n.isChecked)
    attr("clickable", n.isClickable)
    attr("enabled", n.isEnabled)
    attr("focusable", n.isFocusable)
    attr("focused", n.isFocused)
    attr("scrollable", n.isScrollable)
    attr("long-clickable", n.isLongClickable)
    attr("password", n.isPassword)
    attr("selected", n.isSelected)
    attr("bounds", "[${b.left},${b.top}][${b.right},${b.bottom}]")
    out.append(">")
    for (i in 0 until n.childCount) node(n.getChildId(i))?.let { write(it, i) }
    out.append("</node>")
  }

  private fun escape(s: String) = s.replace("&", "&amp;").replace("<", "&lt;").replace(">", "&gt;").replace("\"", "&quot;").replace("\n", "&#10;")

  override fun toString() = out.toString()
}

/** Android's renderer over a buffer. Kept for the process: destroying it with a ripple on screen crashed layoutlib 16.0.1. */
class OffScreen(private val w: Int, private val h: Int) {
  private val reader = android.media.ImageReader.newInstance(w, h, android.graphics.PixelFormat.RGBA_8888, 1)
  private val node = android.graphics.RenderNode("host").apply { setPosition(0, 0, w, h) }
  private val renderer = android.graphics.HardwareRenderer().apply {
    setSurface(reader.surface)
    isOpaque = false
    // The light ThreadedRenderer sets from the theme's defaults: without it nothing casts a shadow.
    val dp = DPI / 160f
    setLightSourceGeometry(WIDTH / 2f, 0f, 500 * dp * (WIDTH / (450 * dp) + 2) / 3, 800 * dp)
    setLightSourceAlpha(0.039f, 0.19f)
    setContentRoot(node)
  }

  fun draw(v: View, to: Bitmap) {
    v.draw(node.beginRecording(w, h))
    node.endRecording()
    val did = renderer.createRenderRequest().syncAndDraw()
    val image = checkNotNull(reader.acquireNextImage()) { "no image, syncAndDraw said $did" }
    val plane = image.planes[0]
    val row = IntArray(w)
    // The host's renderer writes BGRA whatever format was asked for, which is a little-endian ARGB int.
    val pixels = plane.buffer.order(java.nio.ByteOrder.LITTLE_ENDIAN)
    for (y in 0 until h) {
      pixels.position(y * plane.rowStride)
      pixels.asIntBuffer().get(row)
      // The buffer's colours are multiplied by their alpha, and setPixels wants them plain.
      for (x in 0 until w) {
        val p = row[x]
        val a = p ushr 24
        if (a == 255) continue
        fun plain(c: Int) = if (a == 0) 0 else minOf(255, ((p ushr c and 255) * 255 + a / 2) / a) shl c
        row[x] = a shl 24 or plain(16) or plain(8) or plain(0)
      }
      to.setPixels(row, 0, w, 0, y, w, 1)
    }
    image.close()
  }
}

class Screen(private val out: File) {
  private class Window(val root: Any, val view: View, val attrs: WindowManager.LayoutParams)

  private val renderers = HashMap<Point, OffScreen>()
  private var focused: Any? = null
  private var shots = 0

  /** The app's windows on the screen, lowest first. */
  private fun windows(): List<Window> {
    val g = WindowManagerGlobal.getInstance()
    val roots = g.get("mRoots") as List<*>
    val views = g.get("mViews") as List<*>
    val attrs = g.get("mParams") as List<*>
    return roots.indices.map { Window(roots[it]!!, views[it] as View, attrs[it] as WindowManager.LayoutParams) }.filter { it.view.visibility == View.VISIBLE && it.view.width > 0 }
  }

  private fun List<Window>.active() = lastOrNull { it.attrs.flags and WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE == 0 }

  /** Gives the focus to the top window that takes it, as the window manager does. */
  private fun focus() {
    val now = windows().active()?.root
    if (now === focused) return
    focused?.let { old -> if (old in (WindowManagerGlobal.getInstance().get("mRoots") as List<*>)) method(old.javaClass, "windowFocusChanged", 1).on(old, false) }
    now?.let { method(it.javaClass, "windowFocusChanged", 1).on(it, true) }
    focused = now
  }

  private val recording = android.graphics.RenderNode("frame")

  /**
   * Runs the app for [ms], and draws what it marked dirty, as a frame does. With no surface ViewRootImpl
   * skips that, and Compose only finishes a scroll's layout when it draws. Recorded, not rendered.
   */
  private fun frame(ms: Long) {
    pump(ms)
    focus()
    for (w in windows()) {
      val dirty = w.root.get("mDirty") as Rect
      if (dirty.isEmpty) continue
      dirty.setEmpty()
      recording.setPosition(0, 0, w.view.width, w.view.height)
      w.view.draw(recording.beginRecording(w.view.width, w.view.height))
      recording.endRecording()
    }
  }

  /** Whether the main thread has work queued for the next [ms]: Compose updates its nodes 100 ms after a change. */
  private fun due(ms: Long): Boolean {
    var m = Looper.myQueue().get("mMessages") as android.os.Message?
    while (m != null && m.target == null) m = m.get("next") as android.os.Message? // A barrier is no work.
    return m != null && m.`when` < SystemClock.uptimeMillis() + ms
  }

  /** Runs the app until it has asked for no frame and queued nothing for [quiet] ms, or [most] ms have passed (an animation that never ends). */
  fun settle(quiet: Long = 40, most: Long = 1500) {
    val choreographer = android.view.Choreographer.getInstance()
    val end = SystemClock.uptimeMillis() + most
    var last = SystemClock.uptimeMillis()
    while (true) {
      frame(8)
      val now = SystemClock.uptimeMillis()
      if (due(120) || choreographer.get("mFrameScheduled") as Boolean || windows().any { it.root.get("mTraversalScheduled") as Boolean }) last = now
      if (now - last >= quiet || now >= end) return
    }
  }

  fun observe(): Dump? = windows().active()?.let { Dump(it.view) }

  fun save(): Dump? {
    val n = shots++
    File(out, "screen$n.png").outputStream().use { picture().compress(Bitmap.CompressFormat.PNG, 100, it) }
    return observe()?.also { File(out, "screen$n.xml").writeText(it.toString()) }
  }

  /** Every window where it is, with the dimming a dialog asks for under it. */
  fun picture(): Bitmap {
    val screen = Bitmap.createBitmap(WIDTH, HEIGHT, Bitmap.Config.ARGB_8888).apply { eraseColor(android.graphics.Color.BLACK) }
    val c = Canvas(screen)
    for (w in windows()) {
      if (w.attrs.flags and WindowManager.LayoutParams.FLAG_DIM_BEHIND != 0) c.drawColor(((w.attrs.dimAmount * 255).toInt() shl 24))
      val at = IntArray(2).also { w.view.getLocationOnScreen(it) }
      c.drawBitmap(rendered(w.view), at[0].toFloat(), at[1].toFloat(), null)
    }
    return screen
  }

  /** What the app's own render thread would draw, into an off-screen buffer: a software canvas has no RuntimeShader. */
  private fun rendered(v: View): Bitmap {
    val b = Bitmap.createBitmap(v.width, v.height, Bitmap.Config.ARGB_8888)
    try {
      renderers.getOrPut(Point(v.width, v.height)) { OffScreen(v.width, v.height) }.draw(v, b)
      return b
    } catch (t: Throwable) {
      println("HardwareRenderer: $t")
      t.stackTrace.take(6).forEach { println("\tat $it") }
    }
    b.eraseColor(0)
    v.draw(Canvas(b))
    return b
  }

  private fun send(root: Any, e: android.view.InputEvent) = root.javaClass.getMethod("dispatchInputEvent", android.view.InputEvent::class.java).on(root, e)

  /** A finger from one point to another through the window's own input stages; the same point is a tap. */
  fun finger(x1: Float, y1: Float, x2: Float, y2: Float, ms: Long) {
    // The top window there; one that is modal takes a touch outside it too.
    val w =
      checkNotNull(windows().lastOrNull {
        val at = IntArray(2).also { a -> it.view.getLocationOnScreen(a) }
        val modal = it.attrs.flags and (WindowManager.LayoutParams.FLAG_NOT_TOUCH_MODAL or WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE) == 0
        it.attrs.flags and WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE == 0 && (modal || Rect(at[0], at[1], at[0] + it.view.width, at[1] + it.view.height).contains(x1.toInt(), y1.toInt()))
      }) { "no window to touch" }
    val at = IntArray(2).also { w.view.getLocationOnScreen(it) }
    val down = SystemClock.uptimeMillis()
    fun event(action: Int, x: Float, y: Float) =
      MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, x, y, 0).apply { source = InputDevice.SOURCE_TOUCHSCREEN; offsetLocation(-at[0].toFloat(), -at[1].toFloat()) }
    send(w.root, event(MotionEvent.ACTION_DOWN, x1, y1))
    val moves = if (x1 == x2 && y1 == y2) 0 else (ms / 17).toInt().coerceAtLeast(1)
    for (i in 1..moves) {
      frame(17)
      val f = i.toFloat() / moves
      send(w.root, event(MotionEvent.ACTION_MOVE, x1 + (x2 - x1) * f, y1 + (y2 - y1) * f))
    }
    var held = 0L
    while (moves == 0 && held < ms) { frame(10); held += 10 }
    send(w.root, event(MotionEvent.ACTION_UP, x2, y2))
  }

  fun back() {
    val root = checkNotNull(windows().active()) { "no window" }.root
    val down = SystemClock.uptimeMillis()
    for (action in listOf(KeyEvent.ACTION_DOWN, KeyEvent.ACTION_UP)) {
      send(root, KeyEvent(down, SystemClock.uptimeMillis(), action, KeyEvent.KEYCODE_BACK, 0, 0, -1, 0, KeyEvent.FLAG_FROM_SYSTEM, InputDevice.SOURCE_KEYBOARD))
      pump(10)
    }
  }

  /** Text into the focused field, the way a keyboard commits it. */
  fun type(text: String) {
    val field = checkNotNull(windows().active()?.view?.findFocus()) { "nothing has the focus" }
    val info = android.view.inputmethod.EditorInfo().apply { packageName = field.context.packageName; fieldId = field.id }
    val connection = checkNotNull(field.onCreateInputConnection(info)) { "${field.javaClass.name} takes no text" }
    check(connection.commitText(text, 1)) { "the text was refused" }
  }
}

fun configuration() =
  Configuration().apply {
    setToDefaults()
    setLocales(LocaleList(Locale.US))
    fontScale = 1f
    densityDpi = DPI
    screenWidthDp = WIDTH * 160 / DPI
    screenHeightDp = HEIGHT * 160 / DPI
    smallestScreenWidthDp = screenWidthDp
    orientation = Configuration.ORIENTATION_PORTRAIT
    touchscreen = Configuration.TOUCHSCREEN_FINGER
    keyboard = Configuration.KEYBOARD_NOKEYS
    navigation = Configuration.NAVIGATION_NONAV
    uiMode = Configuration.UI_MODE_TYPE_NORMAL or Configuration.UI_MODE_NIGHT_NO
    screenLayout = Configuration.SCREENLAYOUT_SIZE_NORMAL or Configuration.SCREENLAYOUT_LONG_YES or Configuration.SCREENLAYOUT_LAYOUTDIR_LTR
    val screen = Rect(0, 0, WIDTH, HEIGHT)
    windowConfiguration.setBounds(screen)
    windowConfiguration.setAppBounds(screen)
    windowConfiguration.setMaxBounds(screen)
    windowConfiguration.setWindowingMode(1)
    windowConfiguration.setActivityType(1)
  }

/** What system_server's bindApplication call does in the app's process. */
fun bind(app: App, config: Configuration): ActivityThread {
  val make: Constructor<*> = ActivityThread::class.java.getDeclaredConstructor().apply { isAccessible = true }
  val thread = make.newInstance() as ActivityThread
  field(ActivityThread::class.java, "sMainThreadHandler").set(null, thread.handler)
  method(ActivityThread::class.java, "attach", 2).on(thread, false, 0L)
  thread.set("mCoreSettings", Bundle())
  val kind = Class.forName("android.app.ActivityThread\$AppBindData")
  val data = kind.getDeclaredConstructor().apply { isAccessible = true }.newInstance()
  data.set("processName", app.info.processName)
  data.set("appInfo", app.info)
  data.set("providers", app.providers)
  data.set("config", config)
  data.set("compatInfo", CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO)
  data.set("disabledCompatChanges", LongArray(0))
  data.set("mLoggableCompatChanges", LongArray(0))
  data.set("buildSerial", "unknown")
  method(ActivityThread::class.java, "handleBindApplication", 1).on(thread, data)
  return thread
}

/** Frames come from the handler, not from vsync, but a frame still asks the vsync receiver for its timeline. */
fun frames() {
  val choreographer = android.view.Choreographer.getInstance()
  val receiver = Class.forName("android.view.Choreographer\$FrameDisplayEventReceiver").declaredConstructors.first { it.parameterCount == 4 }
  receiver.isAccessible = true
  choreographer.set("mDisplayEventReceiver", receiver.newInstance(choreographer, Looper.getMainLooper(), 0, 0L))
}

/** The steps of a run. */
class Session(val stack: Stack, val screen: Screen) {
  fun run(name: String, arg: String): String {
    fun numbers(n: Int) = arg.split(",").map { it.trim().toFloat() }.also { require(it.size == n) { "$name takes $n numbers" } }
    val said =
      when (name) {
        "tap", "hold" -> {
          val seen = checkNotNull(screen.observe()) { "no window" }
          val (_, at) = checkNotNull(seen.nodes.find { it.first.equals(arg, ignoreCase = true) }) { "no \"$arg\" to tap" }
          screen.finger(at.exactCenterX(), at.exactCenterY(), at.exactCenterX(), at.exactCenterY(), if (name == "hold") 700 else 50)
          "${if (name == "hold") "held" else "tapped"} \"$arg\" at ${at.centerX()},${at.centerY()}"
        }
        "at" -> numbers(2).let { (x, y) -> screen.finger(x, y, x, y, 50); "tapped $arg" }
        "swipe" -> numbers(5).let { (x1, y1, x2, y2, ms) -> screen.finger(x1, y1, x2, y2, ms.toLong()); "swiped $arg" }
        "text" -> { screen.type(arg); "typed \"$arg\"" }
        "back" -> { screen.back(); "went back" }
        else -> error("no step `$name`")
      }
    screen.settle()
    return said
  }

  fun shown(said: String) {
    val seen = screen.save()
    ActivityProof.step("$said; ${if (stack.home) "home, over " else ""}${stack.names.map { it.substringAfterLast('.') }}, ${seen?.nodes?.size ?: 0} nodes")
    println(seen?.nodes.orEmpty().map { it.first }.filter { it.isNotEmpty() })
  }

  companion object {
    val PLAIN = setOf("back")
  }
}

object ActivityProof {
  private val start = System.nanoTime()

  fun step(what: String) = println("%6d ms  %s".format((System.nanoTime() - start) / 1_000_000, what))

  @JvmStatic
  fun main(args: Array<String>) {
    val out = File(args[3]).absoluteFile.apply { mkdirs() }
    val main = Thread.currentThread()
    if ("--serve" !in args) Thread {
        repeat(2) {
          Thread.sleep(if (it == 0) 45_000 else 1_000)
          println("still running; the main thread:")
          main.stackTrace.take(40).forEach { at -> println("\tat $at") }
        }
        Looper.getMainLooper().dump({ println(it) }, "")
        Runtime.getRuntime().halt(2)
      }
      .apply { isDaemon = true }
      .start()
    try {
      run(args, out)
    } catch (t: Throwable) {
      t.printStackTrace(System.out)
      report(out)
      System.out.flush()
      Runtime.getRuntime().halt(1)
    }
    report(out)
  }

  /** What only got an answer nobody wrote: a service's call, and a native that did nothing. */
  fun report(out: File) {
    File(out, "defaults.txt").writeText(synchronized(Fake.log) { Fake.log.toList() }.joinToString("\n", postfix = "\n"))
    File(out, "stubs-called.txt").writeText(Natives.called().entries.sortedByDescending { it.value }.joinToString("\n", postfix = "\n") { "${it.value} ${it.key}" })
  }

  /** An exception on another thread, which on a device ends the app. */
  @Volatile private var crash: String? = null

  private fun run(args: Array<String>, out: File) {
    System.load(args[0])
    // Marks the fonts as sent by system_server, or binding looks for /system/etc's.
    field(android.graphics.Typeface::class.java, "sSystemFontMapBuffer").set(null, java.nio.ByteBuffer.allocate(0))
    step("stubbed ${Natives.stubMissing(File(out, "stubbed.txt"))} natives")
    check(Natives.noHandles(SystemProperties::class.java)) { "SystemProperties.native_find was not replaced" }
    check(Natives.strongRefs(Class.forName("com.android.internal.util.VirtualRefBasePtr"))) { "VirtualRefBasePtr was not replaced" }
    // API 36's is another method, and layoutlib 16 answers it.
    if (android.os.Build.VERSION.SDK_INT < 36) check(Natives.unchangedApks(android.content.res.ApkAssets::class.java)) { "ApkAssets.nativeIsUpToDate was not replaced" }
    if (android.os.Build.VERSION.SDK_INT < 36) check(Natives.streamedAssets(android.content.res.AssetManager::class.java)) { "AssetManager's descriptors were not replaced" }
    SystemProperties.set("debug.choreographer.vsync", "false")
    libcore.io.Libcore.os = Offline(libcore.io.Libcore.os)
    // Asked of the file system /data is on, which a host has none of: no database would open.
    field(Class.forName("android.database.sqlite.SQLiteGlobal"), "sDefaultPageSize").set(null, 4096)
    val apart = System.nanoTime() / 1_000_000 - SystemClock.uptimeMillis()
    if (kotlin.math.abs(apart) > 1000) step("SystemClock was $apart ms off System.nanoTime(); one clock now: ${Natives.oneClock(SystemClock::class.java)}")
    if (Looper.myLooper() == null) @Suppress("DEPRECATION") Looper.prepareMainLooper()
    val config = configuration()
    val fakes = FakeServices()
    field(ServiceManager::class.java, "sCache").set(null, fakes)
    val manager = mapOf<String, Answer>("getService" to { null }, "checkService" to { null })
    val answered = if (android.os.Build.VERSION.SDK_INT >= 36) emptyMap() else manager
    field(ServiceManager::class.java, "sServiceManager").set(null, Fake(answered).implement(Class.forName("android.os.IServiceManager"), answered))
    val app = App(File(args[1]).absoluteFile, File(out, "data").apply { mkdirs() })
    step("parsed ${app.name}")
    val stack = Stack(app, config)
    fakes.answers = services(app, config, stack)
    val thread = bind(app, config)
    stack.thread = thread
    step("bound ${thread.application.javaClass.name}")
    frames()
    Thread.setDefaultUncaughtExceptionHandler { t, e -> crash = "${t.name}: ${e.stackTraceToString().take(3000)}"; println("CRASH $crash") }
    val name = if (args[2] == "LAUNCHER") app.launcher() else args[2]
    val component = ComponentName(app.name, name)
    val intent = Intent(Intent.ACTION_MAIN).setComponent(component).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
    val activity = stack.launch(checkNotNull(app.activity(component)) { "$name is not in the manifest" }, intent)
    step("resumed ${activity.javaClass.name}")
    val screen = Screen(out)
    screen.settle()
    val session = Session(stack, screen)
    session.shown("start")
    var i = 4
    while (i < args.size) {
      val name = args[i++].removePrefix("--")
      if (name == "serve") return serve(session, out)
      session.shown(session.run(name, if (name in Session.PLAIN) "" else args[i++]))
    }
  }

  /** One JSON answer for each line of stdin: {"ok", "ms", "said", "activities"}, and "xml" or "png" for those two. */
  private fun serve(session: Session, out: File) {
    var told = emptySet<String>()
    val lines = java.util.concurrent.LinkedBlockingQueue<String>()
    Thread { generateSequence(::readLine).forEach(lines::add); lines += "quit" }.apply { isDaemon = true }.start()
    println("READY")
    while (true) {
      val line = lines.poll() ?: run { pump(4); null } ?: continue
      if (line == "quit") return
      val began = System.nanoTime()
      val answer = org.json.JSONObject()
      try {
        val (name, rest) = line.trim().split(" ", limit = 2).let { it[0] to it.getOrElse(1) { "" } }
        when (name) {
          "observe" -> answer.put("xml", session.screen.observe()?.toString() ?: "")
          "screenshot" -> File(rest).outputStream().use { session.screen.picture().compress(Bitmap.CompressFormat.PNG, 100, it) }.also { answer.put("png", rest) }
          else -> answer.put("said", session.run(name, rest))
        }
        answer.put("ok", true)
      } catch (t: Throwable) {
        answer.put("ok", false).put("error", t.toString())
      }
      crash?.let { answer.put("ok", false).put("error", "crashed on $it") }
      // What this step got no real answer for, that no step before it did.
      val now = synchronized(Fake.log) { Fake.log.toSet() } + Natives.called().keys
      answer.put("guessed", org.json.JSONArray((now - told).sorted()))
      told = now
      report(out)
      println("ANSWER " + answer.put("ms", (System.nanoTime() - began) / 1_000_000).put("activities", org.json.JSONArray(session.stack.names)))
      System.out.flush()
    }
  }
}
