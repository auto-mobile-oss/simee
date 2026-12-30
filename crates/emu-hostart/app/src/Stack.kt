// The app's activities, and starting them.
package simee.host

import android.app.Activity
import android.app.ActivityThread
import android.app.ActivityManager
import android.app.IRequestFinishCallback
import android.app.ResultInfo
import android.app.servertransaction.PendingTransactionActions
import android.content.ComponentName
import android.content.Intent
import android.content.pm.ActivityInfo
import android.content.res.CompatibilityInfo
import android.content.res.Configuration
import android.os.Binder
import android.os.Bundle
import android.os.Handler
import android.os.IBinder
import android.os.Looper
import android.util.MergedConfiguration
import android.view.Surface
import android.view.WindowManagerGlobal
import android.window.ActivityWindowInfo
import android.window.SizeConfigurationBuckets
import java.lang.reflect.Constructor

/** The app's activities, as an ActivityTaskManager with one task keeps them. */
class Stack(private val app: App, private val config: Configuration, private val permissions: Permissions) {
  private class Entry(val token: IBinder, val info: ActivityInfo, val resultTo: IBinder?, val who: String?, val request: Int, val caller: ComponentName?) {
    var result = Activity.RESULT_CANCELED
    var data: Intent? = null
    var finishing = false
    var stopped = false

    /** Its ActivityClientRecord. */
    lateinit var record: Any

    /** What it was last told of the phone. */
    lateinit var config: Configuration

    /** Which way it wants the screen, as its manifest says or it asked since. */
    var orientation = info.screenOrientation

    /** The sizes at which its resources change. */
    var sizes: SizeConfigurationBuckets? = null
  }

  private val entries = ArrayList<Entry>()
  lateinit var thread: ActivityThread

  /** The last activity went away: a device would show its home screen. */
  var home = false
    private set

  private val main = Handler(Looper.getMainLooper())

  private fun of(token: Any?) = entries.find { it.token === token }

  private val top get() = entries.lastOrNull { !it.finishing }

  /** What the activity of [token] was last told, if there is one. */
  fun configurationOf(token: IBinder?): Configuration? = of(token)?.config

  val names: List<String> get() = entries.map { it.info.name }

  private fun act(name: String, args: Int, vararg a: Any?) = method(ActivityThread::class.java, name, args).on(thread, *a)

  private val client: Map<String, Answer> =
    mapOf(
      "finishActivity" to { a -> finish(a[0], a[1] as Int, a[2] as Intent?) },
      "finishActivityAffinity" to { _ -> entries.reversed().forEach { finish(it.token, Activity.RESULT_CANCELED, null) }; true },
      "getDisplayId" to { _ -> android.view.Display.DEFAULT_DISPLAY },
      "isTopOfTask" to { a -> top?.token === a[0] },
      "getTaskForActivity" to { a -> if (a[1] as Boolean && entries.firstOrNull()?.token !== a[0]) -1 else 1 },
      "getTaskConfiguration" to { _ -> Configuration(config) },
      "setRequestedOrientation" to { a -> of(a[0])?.let { it.orientation = a[1] as Int; main.post { turned() } } },
      "getRequestedOrientation" to { a -> of(a[0])?.orientation ?: ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED },
      "reportSizeConfigurations" to { a -> of(a[0])?.sizes = a[1] as SizeConfigurationBuckets?; null },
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
      "getDeviceConfigurationInfo" to { _ ->
        android.content.pm.ConfigurationInfo().apply {
          reqTouchScreen = config.touchscreen
          reqKeyboardType = config.keyboard
          reqNavigation = config.navigation
          if (config.keyboard != Configuration.KEYBOARD_UNDEFINED && config.keyboard != Configuration.KEYBOARD_NOKEYS) {
            reqInputFeatures = android.content.pm.ConfigurationInfo.INPUT_FEATURE_HARD_KEYBOARD
          }
          // 3.1, or that there is none.
          reqGlEsVersion = if (Natives.hasGl) 0x30001 else android.content.pm.ConfigurationInfo.GL_ES_VERSION_UNDEFINED
        }
      },
      "startActivities" to { a -> (a[3] as Array<*>).map { start(it as Intent, null, a[5] as IBinder?, null, -1) }.min() },
    )

  /** Whether it is the token of an activity that is there. */
  fun has(token: Any?) = of(token)?.finishing == false

  /** A result for the activity of [token], if it is still there. */
  fun result(token: Any?, who: String?, request: Int, code: Int, data: Intent?) {
    main.post { of(token)?.let { deliver(it, who, request, code, data) } }
  }

  /** From the app: resolved now, for its answer, and started once the app's own message is over. */
  fun start(asked: Intent, type: String?, resultTo: IBinder?, who: String?, request: Int): Int {
    if (asked.action == "android.content.pm.action.REQUEST_PERMISSIONS") {
      StoodIn.add(StoodIn.OUTSIDE, "the permission dialog: granted")
      val names = asked.getStringArrayExtra("android.content.pm.extra.REQUEST_PERMISSIONS_NAMES").orEmpty()
      // The user answers once the activity is on the screen: until its result comes, it still hasn't the permission.
      main.post {
        val granted = Intent(asked.action).putExtra("android.content.pm.extra.REQUEST_PERMISSIONS_NAMES", names).putExtra("android.content.pm.extra.REQUEST_PERMISSIONS_RESULTS", permissions.ask(names))
        of(resultTo)?.let { deliver(it, who, request, Activity.RESULT_OK, granted) }
      }
      return ActivityManager.START_SUCCESS
    }
    if (asked.action == "android.app.role.action.REQUEST_ROLE") {
      val given = permissions.askRole(asked.getStringExtra(Intent.EXTRA_ROLE_NAME))
      StoodIn.add(StoodIn.OUTSIDE, "the role dialog: ${if (given) "granted" else "no such role"}")
      main.post { of(resultTo)?.let { deliver(it, who, request, if (given) Activity.RESULT_OK else Activity.RESULT_CANCELED, null) } }
      return ActivityManager.START_SUCCESS
    }
    // There is no share sheet: a chooser goes to the app's own match, when it has one.
    if (asked.action == Intent.ACTION_CHOOSER) StoodIn.add(StoodIn.OUTSIDE, "the share sheet")
    @Suppress("DEPRECATION") val intent = if (asked.action == Intent.ACTION_CHOOSER) asked.getParcelableExtra<Intent>(Intent.EXTRA_INTENT) ?: asked else asked
    val info = app.resolve(intent, type).firstOrNull()
    val phones = if (info == null) phones(asked) else null
    if (phones != null) {
      val given = permissions.askSettings(asked.action)
      StoodIn.add(StoodIn.OUTSIDE, if (given != null) "$phones: $given granted" else "$phones: opened, and closed at once")
      if (request >= 0) main.post { of(resultTo)?.let { deliver(it, who, request, Activity.RESULT_CANCELED, null) } }
      return ActivityManager.START_SUCCESS
    }
    if (info == null) {
      StoodIn.add(StoodIn.OUTSIDE, "another app's activity: ${asked.component?.flattenToShortString() ?: asked.action}")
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

  /** What every phone opens for an intent that names no app, or null. */
  private fun phones(asked: Intent): String? {
    if (asked.component != null || asked.`package` != null) return null
    return when (val action = asked.action) {
      Intent.ACTION_CHOOSER -> "the share sheet"
      Intent.ACTION_OPEN_DOCUMENT, Intent.ACTION_OPEN_DOCUMENT_TREE, Intent.ACTION_CREATE_DOCUMENT, Intent.ACTION_GET_CONTENT -> "the choice of a file"
      android.provider.MediaStore.ACTION_PICK_IMAGES -> "the choice of a photo"
      Intent.ACTION_VIEW -> "the browser".takeIf { asked.scheme == "https" || asked.scheme == "http" }
      Intent.ACTION_MAIN -> "the home screen".takeIf { asked.hasCategory(Intent.CATEGORY_HOME) }
      else -> "the phone's settings".takeIf { action in SETTINGS }
    }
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
    val e = Entry(token, info, resultTo.takeIf { request >= 0 }, who, request, of(resultTo)?.takeIf { request >= 0 }?.let { ComponentName(app.name, it.info.name) })
    entries += e
    home = false
    turn()
    e.config = Configuration(config)
    val make = Class.forName("android.app.ActivityThread\$ActivityClientRecord").declaredConstructors.first { it.parameterCount == 21 }.apply { isAccessible = true }
    val r =
      make.newInstance(
        token, intent, 0, info, Configuration(config), null, null, null, null, null, null, null, true, null,
        thread, Binder(), Binder(), false, Binder(), null, window(),
      )
    e.record = r
    val actions = PendingTransactionActions()
    val activity = act("handleLaunchActivity", 4, r, actions, 0, null) as Activity
    if (e.finishing) return activity // It finished itself in onCreate: gone() is posted.
    act("handleStartActivity", 3, r, actions, null)
    act("handleResumeActivity", 5, r, true, true, false, "host")
    val covers = !ActivityInfo.isTranslucentOrFloating(activity.window.windowStyle)
    if (under != null && covers) stop(under)
    return activity
  }

  private fun window() = ActivityWindowInfo().apply { set(false, screen(), screen()) }

  /** How the activities want the screen turned: as the top one says, or, where it leaves that to them, those it shows under it. */
  private fun wanted(): Int {
    for (e in entries.reversed()) {
      if (e.finishing || e.orientation == ActivityInfo.SCREEN_ORIENTATION_BEHIND) continue
      if (e.orientation == ActivityInfo.SCREEN_ORIENTATION_UNSPECIFIED && !fills(e.info)) continue
      return when {
        e.orientation == ActivityInfo.SCREEN_ORIENTATION_LOCKED -> rotation
        e.orientation == ActivityInfo.SCREEN_ORIENTATION_REVERSE_LANDSCAPE -> Surface.ROTATION_270
        ActivityInfo.isFixedOrientationLandscape(e.orientation) -> Surface.ROTATION_90
        // Nobody holds this phone any other way than upright.
        else -> Surface.ROTATION_0
      }
    }
    return Surface.ROTATION_0
  }

  /** Whether nothing shows through or beside the activity, by its theme. */
  private fun fills(info: ActivityInfo): Boolean {
    val theme = thread.application.resources.newTheme().apply { applyStyle(info.themeResource, true) }
    val style = theme.obtainStyledAttributes(com.android.internal.R.styleable.Window)
    return try { !ActivityInfo.isTranslucentOrFloating(style) } finally { style.recycle() }
  }

  /** Turns the screen as the activities want it, and tells the app's process. */
  private fun turn() {
    val to = wanted()
    if (to == rotation) return
    rotation = to
    config.setTo(configuration())
    act("handleConfigurationChanged", 2, Configuration(config), android.content.Context.DEVICE_ID_DEFAULT)
    android.hardware.display.DisplayManagerGlobal.getInstance().handleDisplayChangeFromWindowManager(android.view.Display.DEFAULT_DISPLAY)
  }

  /** What follows an activity's asking for the screen another way. */
  private fun turned() {
    turn()
    top?.takeIf { !it.stopped }?.let { fit(it) }
  }

  /**
   * Has an activity on the screen as the phone is now: told of what changed, or, where its manifest doesn't say it handles
   * that, started again with the state it saved and [results]. Whether it was started again.
   */
  private fun fit(e: Entry, results: List<ResultInfo>? = null): Boolean {
    val now = Configuration(config)
    if (e.config == now) return false
    // As the phone's: a size its resources don't tell from the one before is no change.
    val changed = SizeConfigurationBuckets.filterDiff(e.config.diffPublicOnly(now), e.config, now, e.sizes)
    e.config = now
    if (changed and e.info.realConfigChanged.inv() == 0) {
      act("handleActivityConfigurationChanged", 4, e.record, Configuration(now), android.view.Display.DEFAULT_DISPLAY, window())
      layAgain()
      return false
    }
    val actions = PendingTransactionActions()
    val again = act("prepareRelaunchActivity", 7, e.token, results, null, changed, MergedConfiguration(now, now), false, window()) ?: return false
    act("handleRelaunchActivity", 2, again, actions)
    e.stopped = false
    if (e.finishing) return true
    act("handleStartActivity", 3, e.record, actions, null)
    act("handleResumeActivity", 5, e.record, true, false, false, "host")
    return true
  }

  /** The window manager's word that the windows have another size: each asks for its own. */
  private fun layAgain() {
    for (root in WindowManagerGlobal.getInstance().get("mRoots") as List<*>) {
      root!!.set("mForceNextWindowRelayout", true)
      method(root.javaClass, "requestLayout", 0).on(root)
    }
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
    turn()
    val next = top
    val to = of(e.resultTo)
    val results = if (to != null && to === next) listOf(ResultInfo(e.who, e.request, e.result, e.data)) else null
    val again = shown && next != null && fit(next, results)
    if (to != null && !(again && results != null)) deliver(to, e.who, e.request, e.result, e.data, resume = false)
    if (shown && next != null && !again) {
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

/** The actions Android's settings have a screen for. */
private val SETTINGS: Set<Any?> by lazy {
  android.provider.Settings::class.java.fields.filter { it.name.startsWith("ACTION_") && it.type == String::class.java }.mapNotNullTo(HashSet()) { it.get(null) }
}

/**
 * What system_server's bindApplication call does in the app's process. [disabled] are the changes in behavior the app doesn't get, and [made] gets the thread before anything of the app's
 * runs: its Application and providers may send broadcasts and start services at once, from any thread.
 */
fun bind(app: App, config: Configuration, disabled: LongArray, made: (ActivityThread) -> Unit): ActivityThread {
  val make: Constructor<*> = ActivityThread::class.java.getDeclaredConstructor().apply { isAccessible = true }
  val thread = make.newInstance() as ActivityThread
  field(ActivityThread::class.java, "sMainThreadHandler").set(null, thread.handler)
  method(ActivityThread::class.java, "attach", 2).on(thread, false, 0L)
  thread.set("mCoreSettings", Bundle())
  made(thread)
  val kind = Class.forName("android.app.ActivityThread\$AppBindData")
  val data = kind.getDeclaredConstructor().apply { isAccessible = true }.newInstance()
  data.set("processName", app.info.processName)
  data.set("appInfo", app.info)
  // Those of this process: a disabled one, or one of another process, never starts here.
  data.set("providers", app.providers.filter { it.enabled && it.applicationInfo.enabled && (it.multiprocess || it.processName == app.info.processName) })
  data.set("config", Configuration(config))
  data.set("compatInfo", CompatibilityInfo.DEFAULT_COMPATIBILITY_INFO)
  data.set("disabledCompatChanges", disabled)
  data.set("mLoggableCompatChanges", LongArray(0))
  data.set("buildSerial", "unknown")
  method(ActivityThread::class.java, "handleBindApplication", 1).on(thread, data)
  return thread
}

/**
 * Frames come from the handler, not from vsync, but a frame still asks the vsync receiver for its timeline: any thread's,
 * as a player of video has a Choreographer of its own.
 */
fun frames() {
  val type = android.view.Choreographer::class.java
  val maker = Class.forName("android.view.Choreographer\$FrameDisplayEventReceiver").declaredConstructors.first { it.parameterCount == 4 }.apply { isAccessible = true }
  val receiver = field(type, "mDisplayEventReceiver")
  val threads = field(type, "sThreadInstance")
  @Suppress("UNCHECKED_CAST") val was = threads.get(null) as ThreadLocal<android.view.Choreographer>
  // It is final, which reflection keeps to: a class's statics are in the class itself.
  unsafe.putObject(type, field(java.lang.reflect.Field::class.java, "offset").getInt(threads).toLong(), object : ThreadLocal<android.view.Choreographer>() {
    override fun get() = was.get()!!.also { if (receiver.get(it) == null) receiver.set(it, maker.newInstance(it, Looper.myLooper(), 0, 0L)) }

    override fun remove() = was.remove()
  })
  android.view.Choreographer.getInstance()
}
