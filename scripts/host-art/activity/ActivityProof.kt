// Starts one Activity of an APK on host ART, with no emulator and no system_server (simee#4487): the
// framework's own ActivityThread, LoadedApk, PhoneWindow and ViewRootImpl run, and in-process fakes
// answer the system services they ask. Then taps a view, and writes what a person would see (a PNG)
// and what `observe` would read (a uiautomator XML dump). A proof, not an API.
//
//   ActivityProof <noop lib> <apk> <activity class> <out dir> [--tap TEXT]...
package simee.host

import android.app.Activity
import android.app.ActivityThread
import android.app.Application
import android.app.ContentProviderHolder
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
import android.view.InputDevice
import android.view.MotionEvent
import android.view.View
import android.view.ViewGroup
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

  @JvmStatic external fun stub(owner: Class<*>, name: String, signature: String): Boolean

  /** SystemClock's uptime on System.nanoTime()'s clock: a frame compares the two, and on a Mac they differ. */
  @JvmStatic external fun oneClock(systemClock: Class<*>): Boolean

  /** SystemProperties.find() finds nothing: layoutlib 15 ends the process there ("supported only on device"). */
  @JvmStatic external fun noHandles(systemProperties: Class<*>): Boolean

  /** An APK is always as it was when opened: layoutlib 15's own answer locks a mutex that isn't there. */
  @JvmStatic external fun unchangedApks(apkAssets: Class<*>): Boolean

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

  /** Stubs what is missing in the boot jars; how many, and the list for the report. */
  fun stubMissing(report: File): Int {
    val none = setOf("missing", "missingCritical").map { entryOf(Natives::class.java.getDeclaredMethod(it)) }.toSet()
    val stubbed = ArrayList<String>()
    val jars = System.getProperty("java.boot.class.path").orEmpty().split(':').filter { "com.android.art" !in it && "i18n" !in it && "conscrypt" !in it }
    for (jar in jars) {
      val dex = try { @Suppress("DEPRECATION") DexFile(jar) } catch (e: Exception) { continue }
      for (name in dex.entries()) {
        val c = try { Class.forName(name, false, null) } catch (t: Throwable) { continue }
        val methods = try { c.declaredMethods } catch (t: Throwable) { continue }
        for (m in methods) {
          if (Modifier.isNative(m.modifiers) && entryOf(m) in none && stub(c, m.name, signature(m))) stubbed += "$name ${m.name}"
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

  /** The package manager's answers about this app. An unknown component is null: NameNotFoundException. */
  val answers: Map<String, Answer> =
    mapOf(
      "getApplicationInfo" to { a -> info.takeIf { a[0] == name } },
      "getPackageInfo" to { a -> if (a[0] == name) packageInfo() else null },
      "getActivityInfo" to { a -> activity(a[0] as ComponentName) },
      "getReceiverInfo" to { a -> receivers.find { it.name == (a[0] as ComponentName).className } },
      "getServiceInfo" to { a -> services.find { it.name == (a[0] as ComponentName).className } },
      "getProviderInfo" to { a -> providers.find { it.name == (a[0] as ComponentName).className } },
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

/** The services an app's process asks while it starts and draws. Any other answers defaults. */
fun services(app: App, config: Configuration): Map<String, Map<String, Answer>> {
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
  val session: Map<String, Answer> =
    mapOf(
      "relayout" to { a ->
        val out = a.last() as WindowRelayoutResult
        for (r in listOf(out.frames.frame, out.frames.displayFrame, out.frames.parentFrame)) r.set(screen)
        out.mergedConfiguration.setConfiguration(config, config)
        0
      },
    )
  val provider = mapOf<String, Answer>("call" to { _ -> Bundle() })
  return mapOf(
    "package" to app.answers,
    "activity" to
      mapOf(
        "getContentProvider" to { a ->
          val authority = a[2] as String
          val info = ProviderInfo().apply { this.authority = authority; name = authority; packageName = "android"; applicationInfo = app.info; exported = true }
          ContentProviderHolder(info).apply {
            this.provider = Fake(provider).implement(IContentProvider::class.java, provider) as Any as IContentProvider
            noReleaseNeeded = true
          }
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

/** ServiceManager's cache, holding a fake for every name but the ones an app can do without. */
class FakeServices : HashMap<String, IBinder>() {
  /** Set once the app is known: reading its manifest asks services already. */
  var answers: Map<String, Map<String, Answer>> = emptyMap()
    set(value) {
      field = value
      clear()
    }

  private val absent = setOf("content_capture", "autofill", "connectivity", "network_watchlist")

  override fun get(key: String): IBinder? = if (key in absent) null else super.get(key) ?: Fake(answers[key].orEmpty()).also { put(key, it) }
}

/** Runs the main Looper for [ms]. */
fun pump(ms: Long) {
  var over = false
  Handler(Looper.getMainLooper()).postDelayed({ over = true }, ms)
  val once = method(Looper::class.java, "loopOnce", 3)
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
      to.setPixels(row, 0, w, 0, y, w, 1)
    }
    image.close()
  }
}

class Screen(private val activity: Activity, private val out: File) {
  private val root = WindowManagerGlobal.getInstance().get("mRoots").let { (it as List<*>).last()!! }
  private var shots = 0

  fun save(): Dump {
    val decor = activity.window.decorView
    val b = rendered(decor)
    val n = shots++
    File(out, "screen$n.png").outputStream().use { b.compress(Bitmap.CompressFormat.PNG, 100, it) }
    return Dump(decor).also { File(out, "screen$n.xml").writeText(it.toString()) }
  }

  private var renderer: OffScreen? = null

  /** What the app's own render thread would draw, into an off-screen buffer: a software canvas has no RuntimeShader. */
  private fun rendered(v: View): Bitmap {
    val (w, h) = v.width to v.height
    val b = Bitmap.createBitmap(w, h, Bitmap.Config.ARGB_8888)
    try {
      val r = renderer ?: OffScreen(w, h).also { renderer = it }
      r.draw(v, b)
      println("drawn by HardwareRenderer")
      return b
    } catch (t: Throwable) {
      println("HardwareRenderer: $t")
      t.stackTrace.take(6).forEach { println("\tat $it") }
    }
    b.eraseColor(0)
    v.draw(Canvas(b))
    return b
  }

  /** A finger down and up at a point, through the window's own input stages. */
  fun tap(x: Float, y: Float) {
    val dispatch = root.javaClass.getMethod("dispatchInputEvent", android.view.InputEvent::class.java)
    val down = SystemClock.uptimeMillis()
    dispatch.on(root, event(down, MotionEvent.ACTION_DOWN, x, y))
    pump(50)
    dispatch.on(root, event(down, MotionEvent.ACTION_UP, x, y))
    pump(500)
  }

  private fun event(down: Long, action: Int, x: Float, y: Float) =
    MotionEvent.obtain(down, SystemClock.uptimeMillis(), action, x, y, 0).apply { source = InputDevice.SOURCE_TOUCHSCREEN }

  fun focus() = method(root.javaClass, "windowFocusChanged", 1).on(root, true)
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

/** What an ActivityTaskManager's launch and resume transaction does. */
fun launch(thread: ActivityThread, app: App, name: String, config: Configuration): Activity {
  val component = ComponentName(app.name, name)
  // Software drawing: there is no GPU and no surface to draw to.
  val info = ActivityInfo(checkNotNull(app.activity(component)) { "$name is not in the manifest" }).apply { flags = flags and ActivityInfo.FLAG_HARDWARE_ACCELERATED.inv() }
  val intent = Intent(Intent.ACTION_MAIN).setComponent(component).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
  val token = Binder()
  val window = ActivityWindowInfo().apply { set(false, Rect(0, 0, WIDTH, HEIGHT), Rect(0, 0, WIDTH, HEIGHT)) }
  val record = Class.forName("android.app.ActivityThread\$ActivityClientRecord")
  val make = record.declaredConstructors.first { it.parameterCount == 21 }.apply { isAccessible = true }
  val r =
    make.newInstance(
      token, intent, 0, info, Configuration(config), null, null, null, null, null, null, null, true, null,
      thread, Binder(), Binder(), false, Binder(), null, window,
    )
  val actions = PendingTransactionActions()
  val activity = method(ActivityThread::class.java, "handleLaunchActivity", 4).on(thread, r, actions, 0, null) as Activity
  method(ActivityThread::class.java, "handleStartActivity", 3).on(thread, r, actions, null)
  method(ActivityThread::class.java, "handleResumeActivity", 5).on(thread, r, true, true, false, "host")
  return activity
}

object ActivityProof {
  private val start = System.nanoTime()

  private fun step(what: String) = println("%6d ms  %s".format((System.nanoTime() - start) / 1_000_000, what))

  @JvmStatic
  fun main(args: Array<String>) {
    val out = File(args[3]).absoluteFile.apply { mkdirs() }
    val main = Thread.currentThread()
    Thread {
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
      File(out, "defaults.txt").writeText(Fake.log.joinToString("\n", postfix = "\n"))
      System.out.flush()
      Runtime.getRuntime().halt(1)
    }
    File(out, "defaults.txt").writeText(Fake.log.joinToString("\n", postfix = "\n"))
  }

  private fun run(args: Array<String>, out: File) {
    System.load(args[0])
    // Marks the fonts as sent by system_server, or binding looks for /system/etc's.
    field(android.graphics.Typeface::class.java, "sSystemFontMapBuffer").set(null, java.nio.ByteBuffer.allocate(0))
    step("stubbed ${Natives.stubMissing(File(out, "stubbed.txt"))} natives")
    check(Natives.noHandles(SystemProperties::class.java)) { "SystemProperties.native_find was not replaced" }
    // API 36's is another method, and layoutlib 16 answers it.
    if (android.os.Build.VERSION.SDK_INT < 36) check(Natives.unchangedApks(android.content.res.ApkAssets::class.java)) { "ApkAssets.nativeIsUpToDate was not replaced" }
    SystemProperties.set("debug.choreographer.vsync", "false")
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
    fakes.answers = services(app, config)
    val thread = bind(app, config)
    step("bound ${thread.application.javaClass.name}")
    frames()
    val activity = launch(thread, app, args[2], config)
    step("resumed ${activity.javaClass.name}")
    pump(1000)
    val screen = Screen(activity, out)
    screen.focus()
    pump(500)
    var seen = screen.save()
    step("drew ${activity.window.decorView.width}x${activity.window.decorView.height}, ${seen.nodes.size} nodes")
    println(seen.nodes.map { it.first }.filter { it.isNotEmpty() })
    var i = 4
    while (i + 1 < args.size && args[i] == "--tap") {
      val (_, at) = checkNotNull(seen.nodes.find { it.first.equals(args[i + 1], ignoreCase = true) }) { "no \"${args[i + 1]}\" to tap" }
      screen.tap(at.exactCenterX(), at.exactCenterY())
      seen = screen.save()
      step("tapped \"${args[i + 1]}\" at ${at.centerX()},${at.centerY()}")
      println(seen.nodes.map { it.first }.filter { it.isNotEmpty() })
      i += 2
    }
  }
}
