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
import android.view.WindowManager
import android.view.WindowManagerGlobal
import android.view.WindowRelayoutResult
import java.io.File
import java.util.Locale

/** The phone's screen: a common size, in pixels, at its usual density. */
const val WIDTH = 1080
const val HEIGHT = 2400
const val DPI = 420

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
class Offline(os: libcore.io.Os) : libcore.io.ForwardingOs(os) {
  override fun android_getaddrinfo(node: String?, hints: android.system.StructAddrinfo?, netId: Int): Array<java.net.InetAddress> {
    StoodIn.add(StoodIn.OUTSIDE, "the network: a name to look up")
    throw android.system.GaiException("android_getaddrinfo", android.system.OsConstants.EAI_NODATA)
  }

  override fun connect(fd: java.io.FileDescriptor?, address: java.net.InetAddress?, port: Int) {
    StoodIn.add(StoodIn.OUTSIDE, "the network: a connection")
    throw android.system.ErrnoException("connect", android.system.OsConstants.ENETUNREACH)
  }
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
          // Settings are all unset, as this phone has them; any other is an app this process lacks.
          if (authority != "settings") StoodIn.add(StoodIn.OUTSIDE, "another app's content provider: $authority")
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
