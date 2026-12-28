// Starts an APK's activity on host ART, with no emulator and no system_server (simee#4487): the framework's own
// ActivityThread, LoadedApk, PhoneWindow and ViewRootImpl run, and in-process stand-ins answer the system services they
// ask, an activity stack and window layout included. Then does the steps it was given, in this one process, and ends.
//
//   SimeeRunner --results FILE ... --main simee.host.HostApp LIB RESOURCES APK ACTIVITY WORK STEPS [REVIEWED]
//
// LIB is native/hostapp.c built for this host, RESOURCES the image's framework-res.apk, ACTIVITY a class name or empty
// for the launcher's, STEPS a file of JSON lines (`sim_core::host_app::Step::to_json`), and REVIEWED, for a strict run,
// a file of the stand-ins that may be used. With --wait for APK and nothing for ACTIVITY and STEPS, it gets the framework
// ready, gives back the memory that took, and waits for a line on its standard input: a JSON object with `apk`, `activity`,
// `steps` and maybe `reviewed`. RESULTS gets a JSON line for each thing done (`sim_core::host_app::parse`).
package simee.host

import android.app.ActivityThread
import android.content.ComponentName
import android.content.Intent
import android.graphics.Bitmap
import android.os.Looper
import android.os.ServiceManager
import android.os.SystemClock
import android.os.SystemProperties
import java.io.File
import java.io.FileOutputStream
import org.json.JSONArray
import org.json.JSONObject

/** Why a step couldn't be done: nothing the app did. */
class StepError(why: String) : Exception(why)

/** The value, or a [StepError] that says what is missing. */
fun <T : Any> T?.orStep(why: () -> String): T = this ?: throw StepError(why())

object HostApp {
  private lateinit var results: FileOutputStream
  private var began = System.nanoTime()

  /** An exception on a thread other than the main one, which on a device ends the app. */
  @Volatile private var crash: String? = null

  @Synchronized private fun write(event: String, o: JSONObject) = results.write("${o.put("event", event)}\n".toByteArray())

  private fun ms(since: Long) = (System.nanoTime() - since) / 1_000_000

  private fun trace(t: Throwable) = t.stackTraceToString().take(6000)

  @JvmStatic
  fun main(args: Array<String>) {
    results = FileOutputStream(args[0], true)
    try {
      if (args[3] == "--missing-natives") listMissing(args[1], args[2], args[4]) else run(args.drop(1))
    } catch (t: Throwable) {
      write("failed", JSONObject().put("error", t.toString()).put("stack", trace(t)).put("stood_in", StoodIn.take()))
    }
    write("done", JSONObject())
  }

  /** A run with no app: which of the framework's natives this host lacks, once all that answer them are there. */
  private fun listMissing(lib: String, resources: String, out: String) {
    System.load(lib)
    systemResources(File(resources))
    File(out).writeText(Natives.missingInBootJars().joinToString("") { "$it\n" })
  }

  private fun run(args: List<String>) {
    val (lib, resources, apk, activity, work) = args
    System.load(lib)
    prepareFramework(File(resources), File(work), File(args[6]))
    val permissions = Permissions(File(resources))
    if (apk != "--wait") return start(lib, resources, permissions, apk, activity, work, args[5], args.getOrNull(7))
    Preload.run()
    Natives.giveBack()
    write("waiting", JSONObject().put("ms", ms(began)))
    // Nothing comes when whoever would have asked has ended.
    val asked = JSONObject(System.`in`.bufferedReader().readLine() ?: return)
    began = System.nanoTime()
    start(lib, resources, permissions, asked.getString("apk"), asked.getString("activity"), work, asked.getString("steps"), asked.optString("reviewed").ifEmpty { null })
  }

  private fun start(lib: String, resources: String, permissions: Permissions, apk: String, activity: String, work: String, given: String, listed: String?) {
    val steps = File(given).readLines().filter { it.isNotBlank() }.map(::JSONObject)
    listed?.let { reviewed ->
      StoodIn.strict(File(reviewed).readLines().toSet()) {
        // From whichever thread asked, before it gets its answer.
        write("refused", JSONObject().put("stood_in", it))
        write("done", JSONObject())
        Runtime.getRuntime().halt(0)
      }
    }
    val config = configuration()
    val fakes = FakeServices()
    field(ServiceManager::class.java, "sCache").set(null, fakes)
    // Asked only for a service the cache has none of.
    val answered = listOf("getService", "checkService", "getService2").associateWith<String, Answer> { name ->
      { _ -> if (name.endsWith('2')) Fake.noService(Class.forName("android.os.Service")) else null }
    }
    field(ServiceManager::class.java, "sServiceManager").set(null, Fake(answered).implement(Class.forName("android.os.IServiceManager"), answered))
    fakes.answers = mapOf("permissionmgr" to permissions.answers)
    val app = App(File(apk), File(work, "app").apply { mkdirs() }, permissions)
    permissions.app = app
    // There only on a host the loader is for.
    val loader = File(lib).resolveSibling("libsimee_loader.dylib")
    if (loader.isFile) Natives.loadLibraries(loader, File(apk), File(app.info.nativeLibraryDir))
    val stack = Stack(app, config, permissions)
    fakes.answers = services(app, config, stack, permissions)
    Thread.setDefaultUncaughtExceptionHandler { t, e -> crash = "on ${t.name}: ${trace(e)}" }
    val thread = bind(app, config)
    stack.thread = thread
    frames()
    val component = ComponentName(app.name, activity.ifEmpty { app.launcher() })
    val info = checkNotNull(app.activity(component)) { "${component.className} is not an activity in the APK's manifest" }
    stack.launch(info, Intent(Intent.ACTION_MAIN).setComponent(component).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK))
    val screen = Screen()
    screen.settle()
    crash?.let { error("the app crashed $it") }
    // As ActivityThread does once the first screen is up: ART drops what only a start needs.
    method(dalvik.system.VMRuntime::class.java, "notifyStartupCompleted", 0).on(dalvik.system.VMRuntime.getRuntime())
    write("started", JSONObject().put("package", app.name).put("activity", component.className).put("ms", ms(began)).put("first_frame_ms", (screen.firstFrame - began) / 1_000_000).put("stood_in", StoodIn.take()))
    val session = Session(screen)
    for (step in steps) if (!perform(step, session, stack, screen)) return
  }

  /** Does one step and tells it; false when no other can follow. */
  private fun perform(step: JSONObject, session: Session, stack: Stack, screen: Screen): Boolean {
    val at = System.nanoTime()
    val answer = JSONObject()
    var ok = true
    fun crashed(how: String) {
      ok = false
      answer.put("crashed", true).put("error", "the app crashed $how")
    }
    try {
      session.run(step, answer)
    } catch (e: StepError) {
      ok = false
      answer.put("error", e.message)
    } catch (t: Throwable) {
      crashed("on main: ${trace(t)}")
    }
    crash?.let(::crashed)
    val seen = try { screen.observe() } catch (t: Throwable) { null }
    answer.put("ok", ok).put("ms", ms(at)).put("activities", JSONArray(stack.names)).put("home", stack.home)
      .put("texts", JSONArray(seen?.nodes.orEmpty().map { it.first }.filter { it.isNotEmpty() }))
      .put("stood_in", StoodIn.take())
    write("step", answer)
    return ok
  }

  /** The framework as an app's process finds it, before anything of the app's runs. */
  private fun prepareFramework(resources: File, work: File, natives: File) {
    systemResources(resources)
    // Marks the fonts as sent by system_server, or binding looks for /system/etc's.
    field(android.graphics.Typeface::class.java, "sSystemFontMapBuffer").set(null, java.nio.ByteBuffer.allocate(0))
    Natives.answerMissing(natives, natives.resolveSibling("${natives.nameWithoutExtension}.txt"))
    check(Natives.noHandles(SystemProperties::class.java)) { "SystemProperties.native_find was not replaced" }
    check(Natives.strongRefs(Class.forName("com.android.internal.util.VirtualRefBasePtr"))) { "VirtualRefBasePtr was not replaced" }
    // API 36's are other methods, and layoutlib 16 answers them.
    if (android.os.Build.VERSION.SDK_INT < 36) {
      check(Natives.unchangedApks(android.content.res.ApkAssets::class.java)) { "ApkAssets.nativeIsUpToDate was not replaced" }
      check(Natives.streamedAssets(android.content.res.AssetManager::class.java)) { "AssetManager's descriptors were not replaced" }
    }
    SystemProperties.set("debug.choreographer.vsync", "false")
    libcore.io.Libcore.os = Offline(libcore.io.Libcore.os)
    // Asked of the file system /data is on, which a host has none of: no database would open.
    field(Class.forName("android.database.sqlite.SQLiteGlobal"), "sDefaultPageSize").set(null, 4096)
    if (kotlin.math.abs(System.nanoTime() / 1_000_000 - SystemClock.uptimeMillis()) > 1000) {
      check(Natives.oneClock(SystemClock::class.java)) { "SystemClock was not put on System.nanoTime()'s clock" }
      Natives.clockAnswered = true
    }
    noMemoryReports()
    System.setProperty("java.io.tmpdir", work.path)
    if (Looper.myLooper() == null) @Suppress("DEPRECATION") Looper.prepareMainLooper()
  }

  /**
   * Android reports a process's memory to statsd after a garbage collection. There is no statsd here, and on a Mac no
   * /proc to read it from: the report would end the app at its first collection. API 35 has no such flag.
   */
  private fun noMemoryReports() {
    val flags = runCatching { Class.forName("com.android.libcore.readonly.Flags") }.getOrNull() ?: return
    val held = runCatching { field(flags, "FEATURE_FLAGS") }.getOrNull() ?: return
    val real = held.get(null)
    held.set(null, java.lang.reflect.Proxy.newProxyInstance(held.type.classLoader, arrayOf(held.type)) { _, m, args ->
      if (m.name == "nativeMetrics") false else m.invoke(real, *(args ?: arrayOf()))
    })
  }

  /**
   * The system's resources, which Resources.getSystem looks for in /system/framework: what
   * AssetManager.createSystemAssetsInZygoteLocked does, less the image's overlays, whose lookup needs a digest and so
   * Conscrypt's native library, which not every host ART has.
   */
  private fun systemResources(apk: File) {
    val assets = android.content.res.AssetManager::class.java
    val kind = android.content.res.ApkAssets::class.java
    val system = field(kind, "PROPERTY_SYSTEM").getInt(null)
    val apks = arrayOf(android.content.res.ApkAssets.loadFromPath(apk.path, system))
    field(assets, "sSystemApkAssets").set(null, apks)
    field(assets, "sSystemApkAssetsSet").set(null, android.util.ArraySet(apks))
    val made = assets.getDeclaredConstructor(java.lang.Boolean.TYPE).apply { isAccessible = true }.newInstance(true)
    method(assets, "setApkAssets", 2).on(made, apks, false)
    field(assets, "sSystem").set(null, made)
  }
}

/** The steps, one at a time. */
class Session(private val screen: Screen) {
  /** Does [step], and puts what it has to show in [answer]. */
  fun run(step: JSONObject, answer: JSONObject) {
    fun number(k: String) = step.getDouble(k).toFloat()
    when (val name = step.getString("do")) {
      "observe" -> { answer.put("xml", screen.observe().orStep { "the app has no window" }.toString()); return }
      "screenshot" -> { File(step.getString("path")).outputStream().use { screen.picture().compress(Bitmap.CompressFormat.PNG, 100, it) }; return }
      "tap", "hold" -> {
        val (x, y) = if (step.has("text")) find(step.getString("text")) else number("x") to number("y")
        answer.put("x", x.toInt()).put("y", y.toInt())
        screen.finger(x, y, x, y, if (name == "hold") 700 else 50)
      }
      "swipe" -> screen.finger(number("x"), number("y"), number("to_x"), number("to_y"), step.getLong("ms"))
      "text" -> screen.type(step.getString("text"))
      "back" -> screen.back()
      else -> throw StepError("no step `$name`")
    }
    screen.settle()
  }

  /** The middle of the first element with this text or description. */
  private fun find(text: String): Pair<Float, Float> {
    val seen = screen.observe().orStep { "the app has no window" }
    val (_, at) = seen.nodes.find { it.first.equals(text, ignoreCase = true) }.orStep { "nothing on the screen says \"$text\"" }
    return at.exactCenterX() to at.exactCenterY()
  }
}
