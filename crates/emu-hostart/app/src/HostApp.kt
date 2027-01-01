// Starts an APK's activity on host ART, with no emulator and no system_server (simee#4487): the framework's own
// ActivityThread, LoadedApk, PhoneWindow and ViewRootImpl run, and in-process stand-ins answer the system services they
// ask, an activity stack and window layout included. Then does the steps it was given, in this one process, and ends.
//
//   SimeeRunner --results FILE ... --main simee.host.HostApp LIB RESOURCES APK ACTIVITY WORK STEPS NATIVES [REVIEWED [TOKEN]]
//
// LIB is native/hostapp.c built for this host, RESOURCES the image's framework-res.apk, ACTIVITY a class name or empty
// for the launcher's, STEPS a file of JSON lines (`sim_core::host_app::Step::to_json`), and REVIEWED, for a strict run,
// a file of the stand-ins that may be used, else empty. With TOKEN the run stays after its steps and takes changes from
// the host until that is gone (Live.kt); with a file `fed` in WORK it stays and does the steps that come (Fed.kt).
// RESULTS gets a JSON line for each thing done (`sim_core::host_app::parse`).
package simee.host

import android.app.ActivityThread
import android.content.ComponentName
import android.content.Intent
import android.content.pm.Signature
import android.graphics.Bitmap
import android.os.Handler
import android.os.Looper
import android.os.ServiceManager
import android.os.SystemClock
import android.os.SystemProperties
import java.io.File
import java.io.FileOutputStream
import java.util.concurrent.FutureTask
import org.json.JSONArray
import org.json.JSONObject

/** Why a step couldn't be done: nothing the app did. */
class StepError(why: String) : Exception(why)

/** The value, or a [StepError] that says what is missing. */
fun <T : Any> T?.orStep(why: () -> String): T = this ?: throw StepError(why())

object HostApp {
  private lateinit var results: FileOutputStream
  private val began = System.nanoTime()

  /** An exception on a thread other than the main one, which on a device ends the app. */
  @Volatile private var crash: String? = null

  /** In a run that stays, the host's end of it. */
  private var live: Live? = null

  /** The app threw in a step: no other can follow. */
  private var gone = false

  @Synchronized private fun write(event: String, o: JSONObject) {
    results.write("${o.put("event", event)}\n".toByteArray())
    live?.tell(event, o)
  }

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
    Spans.write()
    write("done", JSONObject())
    over = true
  }

  /** Whether the run ended by itself. */
  @Volatile private var over = false

  /** What a thread threw and nobody caught, before the app's own handler is told, which may end the process. */
  @Volatile private var uncaught: String? = null

  /** An app may end its own process, as one does that can't go on: said, with where it did. */
  private fun tellAnExit() {
    method(Thread::class.java, "setUncaughtExceptionPreHandler", 1)
      .on(null, Thread.UncaughtExceptionHandler { t, e -> uncaught = "on ${t.name}: ${trace(e)}" })
    Runtime.getRuntime().addShutdownHook(Thread {
      if (over) return@Thread
      val by = Thread.getAllStackTraces().entries.find { (_, s) -> s.any { it.className == "java.lang.Runtime" && it.methodName == "exit" } } ?: return@Thread
      val where = by.value.dropWhile { it.className != "java.lang.Runtime" }.joinToString("") { "\n\tat $it" }
      val first = uncaught?.let { "$it\n" } ?: ""
      write("failed", JSONObject().put("error", "the app ended its own process").put("stack", "${first}ended on ${by.key.name}:$where".take(6000)).put("stood_in", StoodIn.take()))
      write("done", JSONObject())
    })
  }

  /** A run with no app: which of the framework's natives this host lacks, once all that answer them are there. */
  private fun listMissing(lib: String, resources: String, out: String) {
    System.load(lib)
    systemResources(File(resources))
    File(out).writeText(Natives.missingInBootJars().joinToString("") { "$it\n" })
  }

  private fun run(args: List<String>) {
    val (lib, resources, apk, activity, work) = args
    val steps = File(args[5]).readLines().filter { it.isNotBlank() }.map(::JSONObject)
    System.load(lib)
    Spans.begin(File(work))
    Spans.of("framework") { prepareFramework(File(resources), File(work), File(args[6])) }
    val token = args.getOrNull(8)
    if (token != null) live = Live()
    val fed = if (File(work, "fed").exists()) Fed() else null
    args.getOrNull(7)?.ifEmpty { null }?.let { reviewed ->
      StoodIn.strict(File(reviewed).readLines().toSet()) {
        // From whichever thread asked, before it gets its answer.
        write("refused", JSONObject().put("stood_in", it))
        write("done", JSONObject())
        Runtime.getRuntime().halt(0)
      }
    }
    tellAnExit()
    val config = Spans.of("configuration") { configuration() }
    val fakes = FakeServices()
    field(ServiceManager::class.java, "sCache").set(null, fakes)
    // Asked only for a service the cache has none of.
    val answered = listOf("getService", "checkService", "getService2").associateWith<String, Answer> { name ->
      { _ -> if (name.endsWith('2')) Fake.noService(Class.forName("android.os.Service")) else null }
    }
    field(ServiceManager::class.java, "sServiceManager").set(null, Fake(answered).implement(Class.forName("android.os.IServiceManager"), answered))
    // What an app's process does as it starts: the framework's modules (media, telephony, NFC) find their services by it.
    method(android.app.ActivityThread::class.java, "initializeMainlineModules", 0).on(null)
    // What the zygote does for them all: an app then finds "AndroidKeyStore" among its security providers. Every start
    // asks for those, and making them takes 30 ms: beside what comes before the app's own code.
    val providers = FutureTask { Spans.of("security_providers") { method(Class.forName("android.security.keystore2.AndroidKeyStoreProvider"), "install", 0).on(null) } }
    Thread(providers, "providers").start()
    val permissions = Spans.of("permissions") { Permissions(File(resources)) }
    WiFi.permissions = permissions
    fakes.answers = mapOf("permissionmgr" to permissions.answers)
    fun signers(of: String) = File(work, "$of.txt").readLines().filter { it.isNotBlank() }.map(::Signature)
    Spans.of("sandbox_tested") { awaitSandbox(File(work, "sandbox-tested")) }
    val platform = Platform(File(resources), signers("platform-signers"), permissions)
    val app = Spans.of("parse_apk") { App(File(apk), File(work, "app").apply { mkdirs() }, File(resources).parentFile!!, permissions, signers("signers"), platform) }
    permissions.app = app
    permissions.give(File(work, "grants.txt").takeIf { it.isFile }?.readLines().orEmpty())
    animations = !File(work, "no-animations").exists()
    Fonts.dir = File(File(work, "fonts.txt").readText())
    // What /proc says of the process, which some apps read their own name from.
    File(work, "cmdline").writeText("${app.info.processName}\u0000")
    // There only on a host the loader is for.
    val loader = File(lib).resolveSibling(Natives.loaderFile)
    if (loader.isFile) Spans.of("native_libraries") { Natives.loadLibraries(loader, app.apks, File(app.info.nativeLibraryDir), Fonts.dir, File(work, "opengl.txt").takeIf { it.isFile }?.let { File(it.readText()) }) }
    if (WiFi.on && Natives.hasLoader) {
      Natives.network(File(work, "online").readText(), WiFi.may("android.permission.INTERNET"))
      File(work, "dns.txt").takeIf { it.isFile }?.let {
        val config = it.readText()
        Natives.dns(config)
        WiFi.servers = config.lines().filter { l -> l.startsWith("server ") }.map { l -> l.removePrefix("server ").substringBeforeLast(':').trim('[', ']') }
      }
    }
    File(work, "shape.json").takeIf { WiFi.on && it.isFile }?.let { Shaper.apply(work, JSONObject(it.readText())) }
    val stack = Stack(app, config, permissions)
    fakes.answers = Spans.of("services") { services(app, config, stack, permissions) }
    Thread.setDefaultUncaughtExceptionHandler { t, e ->
      crash = "on ${t.name}: ${trace(e)}"
      Handler(Looper.getMainLooper()).post {} // In a run that stays the main thread may wait for its next message.
    }
    providers.get()
    val thread = Spans.of("bind_application") { bind(app, config, disabledChanges(File(resources).parentFile!!, app.info.targetSdkVersion)) { stack.thread = it } }
    // The host has them checked once only (`mapped::checked`).
    File(work, "opened.txt").writeText(app.opened().joinToString("\n"))
    if (token != null) live?.attach(token)
    frames()
    val component = ComponentName(app.name, activity.ifEmpty { app.launcher() })
    val info = checkNotNull(app.activity(component)) { "${component.className} is not an activity in the APK's manifest" }
    Spans.of("launch_activity") { stack.launch(info, Intent(Intent.ACTION_MAIN).setComponent(component).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)) }
    val screen = Screen()
    Spans.of("settle") { screen.settle() }
    crash?.let { error("the app crashed $it") }
    // As ActivityThread does once the first screen is up: ART drops what only a start needs, and records what one used.
    method(dalvik.system.VMRuntime::class.java, "notifyStartupCompleted", 0).on(dalvik.system.VMRuntime.getRuntime())
    write("started", JSONObject().put("package", app.name).put("activity", component.className).put("ms", ms(began)).put("stood_in", StoodIn.take()))
    val session = Session(screen, work)
    for (step in steps) if (!Spans.of("step") { perform(step, session, stack, screen) }) return
    live?.serve(screen) { crash?.let { error("the app crashed $it") } }
    while (fed != null && !gone) {
      val step = fed.next(screen) { crash?.let { error("the app crashed $it") } } ?: return
      Spans.of("step") { perform(step, session, stack, screen) }
    }
  }

  /**
   * Waits until the host has seen that the sandbox holds, which it tests while this process starts. Nothing of the app's
   * is opened before. The host ends this process when the test fails.
   */
  private fun awaitSandbox(tested: File) {
    while (!tested.exists()) Thread.sleep(1)
  }

  /** Does one step and tells it; false when no other can follow. */
  private fun perform(step: JSONObject, session: Session, stack: Stack, screen: Screen): Boolean {
    val at = System.nanoTime()
    val answer = JSONObject()
    var ok = true
    fun crashed(how: String) {
      ok = false
      gone = true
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
    answer.put("ok", ok).put("ms", ms(at)).put("activities", JSONArray(stack.names)).put("home", stack.home).put("width", screen().width()).put("height", screen().height())
      .put("texts", JSONArray(screen.texts()))
      .put("stood_in", StoodIn.take())
    if (Shaper.on) answer.put("net", Shaper.seen())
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
    Natives.pixels()
    Surfaces.install()
    Codecs.install(work)
    Sounds.install()
    EmptyWebView.install()
    // API 36's are other methods, and layoutlib 16 answers them.
    if (android.os.Build.VERSION.SDK_INT < 36) {
      check(Natives.unchangedApks(android.content.res.ApkAssets::class.java)) { "ApkAssets.nativeIsUpToDate was not replaced" }
      check(Natives.streamedAssets(android.content.res.AssetManager::class.java)) { "AssetManager's descriptors were not replaced" }
    }
    SystemProperties.set("debug.choreographer.vsync", "false")
    // Below what checks each call, which compares with the same numbers.
    val mac = libcore.io.Libcore.os.uname().sysname != "Linux"
    if (mac) libcore.io.Libcore.os.let { it.set("os", Numbers(it.get("os") as libcore.io.Os)) }
    WiFi.on = File(work, "online").exists()
    if (WiFi.on) WiFi.trust(File(File(work, "online").readText()))
    if (WiFi.on) check(Natives.oneNetwork(Class.forName("android.net.NetworkUtils"))) { "NetworkUtils's natives were not replaced" }
    if (WiFi.on) check(Natives.resolver(Class.forName("android.net.NetworkUtils"), Resolver::class.java)) { "NetworkUtils's resolver was not replaced" }
    libcore.io.Libcore.os = if (WiFi.on) HostNetwork(libcore.io.Libcore.os, work.path, mac) else Offline(libcore.io.Libcore.os, work.path)
    // What java.lang.System read of the kernel before: libraries tell Android from others by it.
    val kernel = libcore.io.Libcore.os.uname()
    (field(System::class.java, "unchangeableProps").get(null) as java.util.Properties).apply {
      put("os.name", kernel.sysname)
      put("os.version", kernel.release)
      put("os.arch", kernel.machine)
    }
    // Asked of the file system /data is on, which a host has none of: no database would open.
    field(Class.forName("android.database.sqlite.SQLiteGlobal"), "sDefaultPageSize").set(null, 4096)
    if (kotlin.math.abs(System.nanoTime() / 1_000_000 - SystemClock.uptimeMillis()) > 1000) {
      check(Natives.oneClock(SystemClock::class.java)) { "SystemClock was not put on System.nanoTime()'s clock" }
      Natives.clockAnswered = true
    }
    check(Natives.processFacts(android.os.Process::class.java, SystemClock::class.java, android.os.Debug::class.java)) { "Process's natives were not replaced" }
    noMemoryReports()
    asZygote()
    System.setProperty("java.io.tmpdir", work.path)
    if (Looper.myLooper() == null) @Suppress("DEPRECATION") Looper.prepareMainLooper()
  }

  /** What a phone's zygote sets for every app: which file names go with which kinds of file, and how the app names itself to web servers. */
  private fun asZygote() {
    libcore.content.type.MimeMap.setDefaultSupplier(java.util.function.Supplier { method(Class.forName("android.content.type.DefaultMimeMapFactory"), "create", 0).on(null) as libcore.content.type.MimeMap })
    System.setProperty("http.agent", method(Class.forName("com.android.internal.os.RuntimeInit"), "getDefaultUserAgent", 0).on(null) as String)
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
class Session(private val screen: Screen, private val work: String) {
  /** Does [step], and puts what it has to show in [answer]. */
  fun run(step: JSONObject, answer: JSONObject) {
    fun number(k: String) = step.getDouble(k).toFloat()
    when (val name = step.getString("do")) {
      "observe" -> { answer.put("xml", screen.observe().orStep { screen.none() }.toString()); return }
      "screenshot" -> { File(step.getString("path")).outputStream().use { screen.picture().compress(Bitmap.CompressFormat.PNG, 100, it) }; return }
      "tap", "hold" -> {
        val (x, y) = if (step.has("text")) find(step.getString("text")) else number("x") to number("y")
        answer.put("x", x.toInt()).put("y", y.toInt())
        screen.finger(x, y, x, y, if (name == "hold") 700 else 50)
      }
      "swipe" -> screen.finger(number("x"), number("y"), number("to_x"), number("to_y"), step.getLong("ms"))
      "text" -> screen.type(step.getString("text"))
      "back" -> screen.back()
      "network" -> {
        if (!WiFi.on) throw StepError("the run has no network")
        val shape = step.getJSONObject("shape")
        if (!shape.isNull("error")) throw StepError(shape.getString("error"))
        Shaper.apply(work, shape)
      }
      else -> throw StepError("no step `$name`")
    }
    screen.settle()
  }

  /** The middle of the first element with this text or description. */
  private fun find(text: String): Pair<Float, Float> {
    val seen = screen.observe().orStep { screen.none() }
    val (_, at) = seen.nodes.find { it.first.equals(text, ignoreCase = true) }.orStep { "nothing on the screen says \"$text\"" }
    return at.exactCenterX() to at.exactCenterY()
  }
}
