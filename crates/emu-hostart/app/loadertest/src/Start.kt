// Starts Main with a class loader of its own, as an app's: its libraries come from one directory.
//   Start DEX LIBRARIES [HELPER] -- ARGUMENTS...      HELPER is simee's own library, on host ART only.
// Nothing here is from the Kotlin library: on host ART the helper's dex brings another part of it.
package loadertest

object Start {
  @JvmStatic
  fun main(args: Array<String>) {
    val from = if (args[0].endsWith(".jsonl")) 1 else 0 // the runner puts its results file first
    var split = from
    while (args[split] != "--") split++
    if (split - from > 2) {
      System.load(args[from + 2])
      val natives = Class.forName("simee.host.Natives")
      natives.getMethod("loadsLibraries").invoke(natives.getField("INSTANCE").get(null))
    }
    val rest = java.util.Arrays.copyOfRange(args, split + 1, args.size)
    val loader = dalvik.system.PathClassLoader(args[from], args[from + 1], Start::class.java.classLoader!!.parent)
    try {
      loader.loadClass("loadertest.Main").getMethod("main", Array<String>::class.java).invoke(null, rest)
    } catch (e: java.lang.reflect.InvocationTargetException) {
      System.out.println("ended with " + e.targetException)
    }
    System.out.flush()
    System.err.flush()
    Runtime.getRuntime().halt(0)
  }
}
