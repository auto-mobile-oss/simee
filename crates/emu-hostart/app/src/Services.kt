// What the system services an app asks while it starts and draws answer, and the phone they describe.
package simee.host

import android.app.ContentProviderHolder
import android.content.IContentProvider
import android.content.pm.ParceledListSlice
import android.content.pm.ProviderInfo
import android.content.res.Configuration
import android.graphics.Point
import android.graphics.Rect
import android.os.Bundle
import android.os.LocaleList
import android.view.Display
import android.view.DisplayInfo
import android.view.InputDevice
import android.view.InsetsState
import android.view.Surface
import android.view.View
import android.view.WindowInsets
import android.view.WindowManager
import android.view.WindowManagerGlobal
import android.view.WindowRelayoutResult
import android.view.accessibility.AccessibilityManager
import java.io.File
import java.util.Locale

/** The phone's screen: a common size, in pixels, at its usual density. This is held upright. */
const val WIDTH = 1080
const val HEIGHT = 2400
const val DPI = 420

/** How the screen is turned, a Surface.ROTATION_ number: [Stack] turns it as the activity on top asks. */
@Volatile var rotation = Surface.ROTATION_0

val isWide get() = rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270

/** The screen as it is turned. */
fun screen() = if (isWide) Rect(0, 0, HEIGHT, WIDTH) else Rect(0, 0, WIDTH, HEIGHT)

/** The framework's end of a window. */
private fun rootOf(window: Any?) = (WindowManagerGlobal.getInstance().get("mRoots") as List<*>).firstOrNull { it?.get("mWindow") === window }

private val requests = java.util.concurrent.atomic.AtomicInteger()

/** One an app made, with a number of its own. */
fun request(wanted: android.net.NetworkCapabilities, type: Any): android.net.NetworkRequest =
  android.net.NetworkRequest::class.java.declaredConstructors.first { it.parameterCount == 4 }.apply { isAccessible = true }.newInstance(wanted, -1, requests.incrementAndGet(), type)
    as android.net.NetworkRequest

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

/** Where the app's own files are, which a phone calls /data. */
private fun ownStorage(at: File) =
  android.os.storage.VolumeInfo(android.os.storage.VolumeInfo.ID_PRIVATE_INTERNAL, android.os.storage.VolumeInfo.TYPE_PRIVATE, null, null).apply {
    state = android.os.storage.VolumeInfo.STATE_MOUNTED
    path = at.canonicalPath
  }

/** The phone's own fonts, which some apps open by their paths. */
object Fonts {
  var dir = File("/system/fonts")

  /** Where the file at [path] is here: that of a font, or their list. */
  fun at(path: String?): String? =
    when {
      path == null || !path.startsWith("/system/") -> path
      path == "/system/etc/fonts.xml" -> "$dir/fonts.xml"
      path.startsWith("/system/fonts/") -> "$dir/${path.removePrefix("/system/fonts/")}"
      else -> path
    }
}

/** Files as a phone has them: /data, which SQLite libraries ask the block size of and apps the free space of, is the disk the app's files are on. */
open class Files(os: libcore.io.Os, private val data: String) : libcore.io.ForwardingOs(os) {
  override fun statvfs(path: String?): android.system.StructStatVfs = super.statvfs(if (path == "/data") data else path)

  override fun open(path: String?, flags: Int, mode: Int): java.io.FileDescriptor {
    // A Mac has none of /proc: the loader makes what an app's libraries get of it too.
    val made = if (Natives.hasLoader && path != null && path.startsWith("/proc/") && flags and android.system.OsConstants.O_ACCMODE == 0) Natives.proc(path) else -1
    if (made >= 0) return java.io.FileDescriptor().apply { set("descriptor", made) }
    return super.open(if (path == "/proc/self/cmdline" || path == "/proc/${android.os.Process.myPid()}/cmdline") "$data/cmdline" else Fonts.at(path), flags, mode)
  }

  override fun access(path: String?, mode: Int): Boolean = super.access(Fonts.at(path), mode)

  override fun stat(path: String?): android.system.StructStat = super.stat(Fonts.at(path))

  /** The kernel, as the loader names it to the app's libraries. */
  override fun uname(): android.system.StructUtsname {
    val host = super.uname()
    return if (host.sysname == "Linux") host else android.system.StructUtsname("Linux", "localhost", "6.12.0-simee", "#1 SMP PREEMPT", "aarch64")
  }

  override fun gettid(): Int = if (Natives.hasLoader) Natives.threadId() else super.gettid()

  /** A name nobody knows is said in a phone's words, not the Mac's, which an app's exception carries. */
  override fun gai_strerror(error: Int): String = if (error == android.system.OsConstants.EAI_NODATA) "No address associated with hostname" else super.gai_strerror(error)

  /** Each datagram socket asks to get what is sent to its own groups only, which a Mac has no option for. */
  override fun setsockoptInt(fd: java.io.FileDescriptor?, level: Int, option: Int, value: Int) {
    val own = field(android.system.OsConstants::class.java, "IP_MULTICAST_ALL").getInt(null)
    if (level == android.system.OsConstants.IPPROTO_IP && option == own && value == 0 && super.uname().sysname != "Linux") return
    super.setsockoptInt(fd, level, option, value)
  }
}

/** No network, as an app sees a phone in flight mode: no name resolves, no address is reachable. */
class Offline(os: libcore.io.Os, data: String) : Files(os, data) {
  override fun android_getaddrinfo(node: String?, hints: android.system.StructAddrinfo?, netId: Int): Array<java.net.InetAddress> {
    // An address in numbers, which nobody has to be asked for, and this phone itself.
    if (hints != null && hints.ai_flags and android.system.OsConstants.AI_NUMERICHOST != 0) return super.android_getaddrinfo(node, hints, netId)
    if (node == null || node == "localhost") return arrayOf(java.net.InetAddress.getLoopbackAddress())
    StoodIn.add(StoodIn.OUTSIDE, "the network: a name to look up")
    throw android.system.GaiException("android_getaddrinfo", android.system.OsConstants.EAI_NODATA)
  }

  /**
   * What an app has for a datagram socket where the sandbox allows none (Linux; a Mac's allows one that reaches nobody): an
   * end of a pair whose other end says nothing, and the options it was given.
   */
  private class Deaf(val other: java.io.FileDescriptor) {
    val options = HashMap<Pair<Int, Int>, Int>()
  }

  private val deaf = HashMap<Int, Deaf>()

  private fun deaf(fd: java.io.FileDescriptor?) = synchronized(deaf) { deaf[number(fd)] }

  override fun socket(domain: Int, type: Int, protocol: Int): java.io.FileDescriptor {
    try {
      return super.socket(domain, type, protocol)
    } catch (e: android.system.ErrnoException) {
      val inet = domain == android.system.OsConstants.AF_INET || domain == android.system.OsConstants.AF_INET6
      val kind = type and (android.system.OsConstants.SOCK_CLOEXEC or field(android.system.OsConstants::class.java, "SOCK_NONBLOCK").getInt(null)).inv()
      if (e.errno != android.system.OsConstants.EPERM || !inet || kind != android.system.OsConstants.SOCK_DGRAM) throw e
      val (own, other) = java.io.FileDescriptor() to java.io.FileDescriptor()
      super.socketpair(android.system.OsConstants.AF_UNIX, android.system.OsConstants.SOCK_STREAM or (type and kind.inv()), 0, own, other)
      synchronized(deaf) { deaf[number(own)] = Deaf(other) }
      return own
    }
  }

  override fun getsockoptInt(fd: java.io.FileDescriptor?, level: Int, option: Int): Int {
    val d = deaf(fd) ?: return super.getsockoptInt(fd, level, option)
    if (level == android.system.OsConstants.SOL_SOCKET && option == android.system.OsConstants.SO_TYPE) return android.system.OsConstants.SOCK_DGRAM
    return synchronized(d) { d.options[level to option] } ?: if (level == android.system.OsConstants.SOL_SOCKET) super.getsockoptInt(fd, level, option) else 0
  }

  override fun setsockoptGroupReq(fd: java.io.FileDescriptor?, level: Int, option: Int, value: android.system.StructGroupReq?) {
    if (deaf(fd) == null) super.setsockoptGroupReq(fd, level, option, value)
  }

  override fun setsockoptInt(fd: java.io.FileDescriptor?, level: Int, option: Int, value: Int) {
    deaf(fd)?.let { d -> return synchronized(d) { d.options[level to option] = value } }
    super.setsockoptInt(fd, level, option, value)
  }

  /** Datagram sockets an app gave a port. The sandbox lets nothing be bound, and a phone does without a network: nothing arrives. */
  private val bound = HashMap<Int, java.net.InetSocketAddress>()

  private val descriptor = field(java.io.FileDescriptor::class.java, "descriptor")

  private fun number(fd: java.io.FileDescriptor?) = if (fd == null) -1 else descriptor.getInt(fd)

  override fun bind(fd: java.io.FileDescriptor?, address: java.net.InetAddress?, port: Int) {
    if (getsockoptInt(fd, android.system.OsConstants.SOL_SOCKET, android.system.OsConstants.SO_TYPE) != android.system.OsConstants.SOCK_DGRAM) return super.bind(fd, address, port)
    StoodIn.add(StoodIn.OUTSIDE, "the network: a port to receive on")
    synchronized(bound) {
      val taken = bound.values.map { it.port }
      if (port in taken) throw android.system.ErrnoException("bind", android.system.OsConstants.EADDRINUSE)
      bound[number(fd)] = java.net.InetSocketAddress(address, if (port != 0) port else (40_000..60_000).first { it !in taken })
    }
  }

  override fun getsockname(fd: java.io.FileDescriptor?): java.net.SocketAddress = synchronized(bound) { bound[number(fd)] } ?: super.getsockname(fd)

  override fun close(fd: java.io.FileDescriptor?) {
    synchronized(bound) { bound.remove(number(fd)) }
    synchronized(deaf) { deaf.remove(number(fd)) }?.let { super.close(it.other) }
    super.close(fd)
  }

  private fun unsent(): Nothing {
    StoodIn.add(StoodIn.OUTSIDE, "the network: something to send")
    throw android.system.ErrnoException("sendto", android.system.OsConstants.ENETUNREACH)
  }

  override fun sendto(fd: java.io.FileDescriptor?, bytes: ByteArray?, from: Int, count: Int, flags: Int, address: java.net.InetAddress?, port: Int): Int =
    if (address == null) super.sendto(fd, bytes, from, count, flags, null, port) else unsent()

  override fun sendto(fd: java.io.FileDescriptor?, bytes: java.nio.ByteBuffer?, flags: Int, address: java.net.InetAddress?, port: Int): Int =
    if (address == null) super.sendto(fd, bytes, flags, null, port) else unsent()

  override fun connect(fd: java.io.FileDescriptor?, address: java.net.InetAddress?, port: Int) {
    StoodIn.add(StoodIn.OUTSIDE, "the network: a connection")
    throw android.system.ErrnoException("connect", android.system.OsConstants.ENETUNREACH)
  }
}

private fun service() =
  android.accessibilityservice.AccessibilityServiceInfo().apply {
    eventTypes = -1
    feedbackType = android.accessibilityservice.AccessibilityServiceInfo.FEEDBACK_GENERIC
    // As simee's own says it is: it reads what an app keeps from the others too.
    method(javaClass, "setAccessibilityTool", 1).on(this, true)
  }

/** The app asked for the on-screen keyboard, or focused a field that brings it up: a phone would show one, over the app. */
/** A name for what an app tells of its media: 12 bytes by chance, as a phone's. */
private fun sessionId(): String =
  android.util.Base64.encodeToString(ByteArray(12).also { java.security.SecureRandom().nextBytes(it) }, android.util.Base64.NO_WRAP or android.util.Base64.URL_SAFE)

private fun keyboard() = StoodIn.add(StoodIn.OUTSIDE, "the on-screen keyboard")

/** A window got the focus, or a view in it: the keyboard's service shows one for a field, unless the window says not to. */
private val focused: Answer = { a ->
  val editor = a[3] as Int and com.android.internal.inputmethod.StartInputFlags.IS_TEXT_EDITOR != 0
  val mode = a[4] as Int
  when (mode and WindowManager.LayoutParams.SOFT_INPUT_MASK_STATE) {
    WindowManager.LayoutParams.SOFT_INPUT_STATE_VISIBLE, WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE -> if (editor) keyboard()
    WindowManager.LayoutParams.SOFT_INPUT_STATE_UNSPECIFIED ->
      if (editor && mode and WindowManager.LayoutParams.SOFT_INPUT_MASK_ADJUST == WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE) keyboard()
  }
}

/** The keyboard's service, with no keyboard to show: one that is needed is told. */
private val inputMethod: Map<String, Answer> =
  mapOf(
    "addClient" to { _ -> null },
    "startInputOrWindowGainedFocusAsync" to { a -> focused(a); null },
    "showSoftInput" to { _ -> keyboard(); true },
    "hideSoftInput" to { _ -> false },
    "getImeTrackerService" to { _ -> Fake(emptyMap()).implement(com.android.internal.inputmethod.IImeTracker::class.java, emptyMap()) },
  )

/** Autofill on a phone whose user has chosen no service for it. The app waits five seconds for an answer that doesn't come. */
private val autofill: Map<String, Answer> =
  mapOf("addClient" to 0, "isServiceSupported" to 1, "isServiceEnabled" to 0, "getAutofillServiceComponentName" to 0).mapValues { (_, code) ->
    { a: Array<out Any?> -> a.firstNotNullOf { it as? com.android.internal.os.IResultReceiver }.send(code, Bundle()) }
  }

/** The services an app's process asks while it starts and draws. Any other answers defaults. */
fun services(app: App, config: Configuration, stack: Stack, permissions: Permissions): Map<String, Map<String, Answer>> {
  val mode = Display.Mode(1, WIDTH, HEIGHT, 60f)
  fun display() =
    DisplayInfo().apply {
      val screen = screen()
      displayId = Display.DEFAULT_DISPLAY
      type = Display.TYPE_INTERNAL
      name = "Host ART"
      uniqueId = "local:0"
      rotation = simee.host.rotation
      appWidth = screen.width()
      appHeight = screen.height()
      smallestNominalAppWidth = WIDTH
      smallestNominalAppHeight = WIDTH
      largestNominalAppWidth = HEIGHT
      largestNominalAppHeight = HEIGHT
      logicalWidth = screen.width()
      logicalHeight = screen.height()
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
  val windows = Windows()
  val session: Map<String, Answer> =
    mapOf(
      "addToDisplayAsUser" to { a ->
        rootOf(a[0])?.set("mSurface", WindowSurface())
        windows.add(a[0], a[1] as WindowManager.LayoutParams)
        bars(a[7] as InsetsState)
        WindowManagerGlobal.ADD_FLAG_IN_TOUCH_MODE or WindowManagerGlobal.ADD_FLAG_APP_VISIBLE
      },
      "relayout" to { a ->
        val out = a.last() as WindowRelayoutResult
        out.frames.frame.set(windows.lay(a[0], a[1] as WindowManager.LayoutParams?, a[2] as Int, a[3] as Int))
        for (r in listOf(out.frames.displayFrame, out.frames.parentFrame)) r.set(screen())
        bars(out.insetsState)
        // A covered activity keeps the configuration it had: it is told when it is on the screen again.
        val own = stack.configurationOf(windows.owner(a[0])) ?: config
        out.mergedConfiguration.setConfiguration(own, own)
        val frame = out.frames.frame
        val first = rootOf(a[0])?.let { Surfaces.lay(it, a[4] == View.VISIBLE, frame.width(), frame.height(), (it.get("mWindowAttributes") as WindowManager.LayoutParams).format) }
        if (first == true) WindowManagerGlobal.RELAYOUT_RES_FIRST_TIME else 0
      },
      "remove" to { a -> windows.remove(a[0]) },
      "updateRequestedVisibleTypes" to { a ->
        val shown = a[1] as Int
        if (shown and WindowInsets.Type.ime() != 0) keyboard()
        val bars = WindowInsets.Type.systemBars()
        if (shown and bars != bars) StoodIn.add(StoodIn.OUTSIDE, "the system bars: hidden, and the window is laid out as if they weren't")
      },
    )
  val system = android.content.res.Resources.getSystem()
  // What an app can count on: a number of its own on this phone, and whether things move.
  val number = java.security.MessageDigest.getInstance("SHA-256").digest(app.name.toByteArray()).take(8).joinToString("") { "%02x".format(it) }
  val provider = mapOf<String, Answer>("call" to { a ->
    Bundle().apply {
      if (a[2] == "GET_secure" && a[3] == android.provider.Settings.Secure.ANDROID_ID) putString("value", number)
      // The keyboard every phone has one of. Launchers and fields look at its name.
      if (a[2] == "GET_secure" && a[3] == android.provider.Settings.Secure.DEFAULT_INPUT_METHOD) putString("value", "com.android.inputmethod.latin/.LatinIME")
      if (WiFi.on && a[2] == "GET_global") WiFi.settings[a[3]]?.let { putString("value", it) }
      if (!animations && a[2] == "GET_global" && a[3] in ANIMATION_SCALES) putString("value", "0")
    }
  })
  val running = Running(app, stack, permissions)
  WiFi.announce = running.broadcasts::announce
  val pending = Pending(app, stack, running)
  return mapOf(
    "package" to app.answers,
    "notification" to
      mapOf<String, Answer>(
        // In the run's output too: it often says why an app went no further.
        "enqueueTextToast" to { a ->
          println("toast: ${a[2]}")
          StoodIn.add(StoodIn.OUTSIDE, "a toast: said in the output, not shown")
          true
        },
      ),
    "activity" to
      mapOf<String, Answer>(
        "getContentProvider" to { a ->
          val authority = a[2] as String
          // Settings are all unset, as this phone has them; any other is an app this process lacks.
          if (authority != "settings") StoodIn.add(StoodIn.OUTSIDE, "another app's content provider: $authority")
          val info = ProviderInfo().apply { this.authority = authority; name = authority; packageName = "android"; applicationInfo = app.info; exported = true }
          ContentProviderHolder(info).apply {
            this.provider = Fake(provider).implement(IContentProvider::class.java, provider) as Any as IContentProvider
            noReleaseNeeded = true
          }
        },
        // The framework met something that should never happen: told, with where in the run's output, and gone on from.
        "handleApplicationWtf" to { a ->
          println("wtf, ${a[1]}: ${(a[3] as android.app.ApplicationErrorReport.CrashInfo).stackTrace}")
          StoodIn.add(StoodIn.SERVICE, "android.app.IActivityManager.handleApplicationWtf")
          false
        },
        // The one process there is, in front.
        "getRunningAppProcesses" to { _ ->
          listOf(android.app.ActivityManager.RunningAppProcessInfo(app.info.processName, android.os.Process.myPid(), arrayOf(app.name)).apply {
            uid = app.info.uid
            importance = android.app.ActivityManager.RunningAppProcessInfo.IMPORTANCE_FOREGROUND
          })
        },
        // This process, whose memory is not the phone's to count: what its Java objects take. And a phone with memory to spare.
        "getProcessMemoryInfo" to { a ->
          val used = Runtime.getRuntime().run { totalMemory() - freeMemory() } / 1024
          Array((a[0] as IntArray).size) { android.os.Debug.MemoryInfo().apply { dalvikPss = used.toInt(); dalvikPrivateDirty = used.toInt() } }
        },
        "getMemoryInfo" to { a ->
          (a[0] as android.app.ActivityManager.MemoryInfo).apply {
            totalMem = 8L shl 30
            advertisedMem = totalMem
            availMem = 4L shl 30
            threshold = 256L shl 20
          }
          null
        },
        // The app was installed a moment ago: this is its first process.
        "getHistoricalProcessExitReasons" to { _ -> ParceledListSlice.emptyList<android.os.Parcelable>() },
      ) + running.answers + pending.answers + permissions.process,
    "permissionmgr" to permissions.answers,
    "role" to permissions.roles,
    "webviewupdate" to EmptyWebView.answers,
    "activity_task" to stack.answers + pending.tasks,
    "content" to Observers().answers,
    "clipboard" to Clipboard().answers,
    "input_method" to inputMethod,
    // No spell checker, as on a phone where it is turned off: every text field asks.
    "textservices" to mapOf(
      "getCurrentSpellChecker" to { _ -> null },
      "getCurrentSpellCheckerSubtype" to { _ -> null },
      "isSpellCheckerEnabled" to { _ -> false },
    ),
    "autofill" to autofill,
    // A phone in flight mode: no network, and none to come. A request is taken, and never fulfilled.
    "connectivity" to
      if (WiFi.on) WiFi.connectivity
      else
        listOf("requestNetwork", "listenForNetwork", "pendingRequestForNetwork", "getDefaultRequest").associateWith { _ -> { a: Array<out Any?> ->
          request(a.firstNotNullOfOrNull { it as? android.net.NetworkCapabilities } ?: android.net.NetworkCapabilities(), field(Class.forName("android.net.NetworkRequest\$Type"), "LISTEN").get(null)!!)
        } } + listOf("getActiveNetwork", "getActiveNetworkInfo", "getNetworkCapabilities", "getProxyForNetwork").associateWith { _ -> { _: Array<out Any?> -> null } } +
          mapOf("isActiveNetworkMetered" to { _ -> true }),
    // Someone is looking at the screen.
    "power" to listOf("isInteractive", "isDisplayInteractive").associateWith { _ -> { _: Array<out Any?> -> true } },
    // No SIM: none of its numbers is one.
    "isub" to listOf("getDefaultSubId", "getDefaultSubIdAsUser", "getDefaultDataSubId", "getDefaultSmsSubId", "getDefaultSmsSubIdAsUser", "getDefaultVoiceSubId", "getDefaultVoiceSubIdAsUser", "getPhoneId", "getSlotIndex", "getActiveDataSubscriptionId")
      .associateWith { _ -> { _: Array<out Any?> -> -1 } },
    // On no network, which is in no country: empty, as Android promises text.
    "phone" to mapOf("getNetworkCountryIsoForPhone" to { _ -> "" }),
    "audio" to mapOf(
      "startWatchingRoutes" to { _ -> android.media.AudioRoutesInfo() },
      "trackPlayer" to { _ -> Sounds.player() },
      // Nobody else plays, so an app gets the sound when it asks: one that doesn't, waits.
      "requestAudioFocus" to { _ -> android.media.AudioManager.AUDIOFOCUS_REQUEST_GRANTED },
      "abandonAudioFocus" to { _ -> android.media.AudioManager.AUDIOFOCUS_REQUEST_GRANTED },
      "getStreamMinVolume" to { _ -> 0 },
      "getStreamMaxVolume" to { _ -> 15 },
      "getStreamVolume" to { _ -> 5 },
    ),
    // Sound has one way out, the speaker, and every app's is on it.
    "media_router" to mapOf(
      "getSystemRoutes" to { _ -> listOf(speaker()) },
      "getSystemSessionInfo" to { _ -> onSpeaker(app.name) },
      "getSystemSessionInfoForPackage" to { a -> onSpeaker(a.last() as String) },
    ),
    // In flight mode it is off, and that is a state it tells.
    "wifi" to if (WiFi.on) WiFi.wifi else mapOf(
      "getWifiEnabledState" to { _ -> android.net.wifi.WifiManager.WIFI_STATE_DISABLED },
      "getConnectionInfo" to { _ -> android.net.wifi.WifiInfo::class.java.getDeclaredConstructor().apply { isAccessible = true }.newInstance() },
    ),
    "mount" to mapOf(
      "getVolumeList" to { _ -> arrayOf(sharedStorage(File(app.info.dataDir).resolveSibling("sdcard"))) },
      "getVolumes" to { _ -> arrayOf(ownStorage(File(app.info.dataDir).parentFile!!)) },
      // As the disk has it: nothing here is a cache the system could clear for it.
      // What installd starts an app with.
      "getCacheQuotaBytes" to { _ -> 64L shl 20 },
      "getAllocatableBytes" to { _ -> File(app.info.dataDir).usableSpace },
    ),
    // An accessibility service is on, as simee's is on a device: Compose and Flutter keep their nodes current only then.
    "accessibility" to mapOf(
      // Two numbers in one: that one is on, and which events it wants, which is all.
      "addClient" to { _ -> (AccessibilityManager.STATE_FLAG_ACCESSIBILITY_ENABLED.toLong() shl 32) or 0xffff_ffffL },
      "getEnabledAccessibilityServiceList" to { _ -> listOf(service()) },
      "getInstalledAccessibilityServiceList" to { _ -> ParceledListSlice(listOf(service())) },
      "getRecommendedTimeoutMillis" to { _ -> 0L },
      "getFocusStrokeWidth" to { _ -> system.getDimensionPixelSize(system.getIdentifier("accessibility_focus_highlight_stroke_width", "dimen", "android")) },
      "getFocusColor" to { _ -> system.getColor(system.getIdentifier("accessibility_focus_highlight_color", "color", "android"), null) },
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
    "android.system.keystore2.IKeystoreService/default" to Keys().answers,
    // No screen lock and no finger: a key that asks for its owner can't be made, as on a phone without them.
    "android.service.gatekeeper.IGateKeeperService" to mapOf("getSecureUserId" to { _ -> 0L }),
    "appops" to listOf("checkOperation", "checkOperationRaw", "checkOperationForDevice", "checkOperationRawForDevice").associateWith { _ -> { a: Array<out Any?> -> permissions.operation(a[0] as Int) } },
    "alarm" to mapOf("canScheduleExactAlarms" to { _ -> app.exactAlarms() }),
    "media_metrics" to listOf("getPlaybackSessionId", "getRecordingSessionId", "getTranscodingSessionId", "getEditingSessionId", "getBundleSessionId")
      .associateWith { _ -> { _: Array<out Any?> -> sessionId() } },
    "auth" to mapOf("getAuthenticatorIds" to { _ -> LongArray(0) }),
    "user" to mapOf("isUserUnlockingOrUnlocked" to { _ -> true }, "isUserUnlocked" to { _ -> true }, "isUserRunning" to { _ -> true }),
    "display" to
      mapOf(
        "getDisplayInfo" to { _ -> display() },
        "getWifiDisplayStatus" to { _ -> android.hardware.display.WifiDisplayStatus() },
        "getDisplayIds" to { _ -> intArrayOf(Display.DEFAULT_DISPLAY) },
        "getOverlaySupport" to
          { _ ->
            val made = Class.forName("android.hardware.OverlayProperties").declaredConstructors.first { it.parameterTypes.contentEquals(arrayOf(java.lang.Long.TYPE)) }
            made.apply { isAccessible = true }.newInstance(0L)
          },
        // The screen shows no more colors than sRGB has.
        "getPreferredWideGamutColorSpaceId" to { _ -> android.graphics.ColorSpace.Named.SRGB.ordinal },
        "getStableDisplaySize" to { _ -> Point(WIDTH, HEIGHT) },
      ),
    "window" to
      mapOf(
        "openSession" to { _ -> Fake(session).implement(android.view.IWindowSession::class.java, session) },
        "getCurrentAnimatorScale" to { _ -> if (animations) 1f else 0f },
        "hasNavigationBar" to { _ -> true },
        "getInitialDisplayDensity" to { _ -> DPI },
        "getBaseDisplayDensity" to { _ -> DPI },
      ),
  )
}

private const val SPEAKER = "ROUTE_ID_BUILTIN_SPEAKER"
private const val ROUTES = "com.android.server.media/.SystemMediaRoute2Provider"

private fun speaker() =
  android.media.MediaRoute2Info.Builder(SPEAKER, "Phone")
    .addFeatures(listOf("LIVE_AUDIO", "LIVE_VIDEO", "LOCAL_PLAYBACK").map { "android.media.route.feature.$it" })
    .setType(android.media.MediaRoute2Info.TYPE_BUILTIN_SPEAKER).setSystemRoute(true).setProviderId(ROUTES)
    .setConnectionState(android.media.MediaRoute2Info.CONNECTION_STATE_CONNECTED)
    .setVolumeHandling(android.media.MediaRoute2Info.PLAYBACK_VOLUME_VARIABLE).setVolumeMax(15).setVolume(5).build()

private fun onSpeaker(app: String) =
  android.media.RoutingSessionInfo.Builder("SYSTEM_SESSION", app).setProviderId(ROUTES).setSystemSession(true)
    .addSelectedRoute(SPEAKER).setVolumeHandling(android.media.MediaRoute2Info.PLAYBACK_VOLUME_VARIABLE).setVolumeMax(15).setVolume(5).build()

/** Whether animations take their time. Off, they are at their end at once, as with a phone's developer options. */
var animations = true

/** The settings that say how fast things move. Compose reads the first; a view's animator asks the window manager. */
private val ANIMATION_SCALES =
  setOf<Any?>(
    android.provider.Settings.Global.ANIMATOR_DURATION_SCALE,
    android.provider.Settings.Global.TRANSITION_ANIMATION_SCALE,
    android.provider.Settings.Global.WINDOW_ANIMATION_SCALE,
  )

/** The phone's configuration, with the screen as it is turned. */
fun configuration() =
  Configuration().apply {
    val screen = screen()
    setToDefaults()
    setLocales(LocaleList(Locale.US))
    fontScale = 1f
    densityDpi = DPI
    screenWidthDp = screen.width() * 160 / DPI
    screenHeightDp = screen.height() * 160 / DPI
    smallestScreenWidthDp = WIDTH * 160 / DPI
    orientation = if (isWide) Configuration.ORIENTATION_LANDSCAPE else Configuration.ORIENTATION_PORTRAIT
    touchscreen = Configuration.TOUCHSCREEN_FINGER
    keyboard = Configuration.KEYBOARD_NOKEYS
    navigation = Configuration.NAVIGATION_NONAV
    // As a phone without keys says: they are hidden, and the keyboard isn't.
    keyboardHidden = Configuration.KEYBOARDHIDDEN_NO
    hardKeyboardHidden = Configuration.HARDKEYBOARDHIDDEN_YES
    navigationHidden = Configuration.NAVIGATIONHIDDEN_YES
    uiMode = Configuration.UI_MODE_TYPE_NORMAL or Configuration.UI_MODE_NIGHT_NO
    screenLayout = Configuration.SCREENLAYOUT_SIZE_NORMAL or Configuration.SCREENLAYOUT_LONG_YES or Configuration.SCREENLAYOUT_LAYOUTDIR_LTR or Configuration.SCREENLAYOUT_ROUND_NO
    windowConfiguration.setRotation(rotation)
    windowConfiguration.setDisplayRotation(rotation)
    windowConfiguration.setBounds(screen)
    windowConfiguration.setAppBounds(screen)
    windowConfiguration.setMaxBounds(screen)
    windowConfiguration.setWindowingMode(1)
    windowConfiguration.setActivityType(1)
  }
