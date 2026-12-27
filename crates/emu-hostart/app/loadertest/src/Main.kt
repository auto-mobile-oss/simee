// The loader's test (simee#5573): one Android library, loaded by System.loadLibrary, does things whose results it
// writes down. The same dex and library run on a device and on host ART, and the two texts are compared.
package loadertest

import dalvik.annotation.optimization.CriticalNative
import dalvik.annotation.optimization.FastNative

/** What the library calls, by every kind of method and type. */
open class Peer(val made: String) {
  constructor(i: Int, j: Long, f: Float, d: Double, s: String?, z: Boolean, c: Char) : this("$i $j $f $d $s $z $c")

  @JvmField var bytes: Byte = 0
  @JvmField var chars: Char = '0'
  @JvmField var shorts: Short = 0
  @JvmField var flag = false

  open fun who() = "peer"

  private fun saw(t: String, i: Int, j: Long, f: Float, d: Double, s: String?) { seen = "$t ${who()} $i $j $f $d $s" }

  open fun mV(i: Int, j: Long, f: Float, d: Double, s: String?) = saw("V", i, j, f, d, s)
  open fun mZ(i: Int, j: Long, f: Float, d: Double, s: String?): Boolean { saw("Z", i, j, f, d, s); return i > 0 }
  open fun mB(i: Int, j: Long, f: Float, d: Double, s: String?): Byte { saw("B", i, j, f, d, s); return (-i).toByte() }
  open fun mC(i: Int, j: Long, f: Float, d: Double, s: String?): Char { saw("C", i, j, f, d, s); return '\uffee' }
  open fun mS(i: Int, j: Long, f: Float, d: Double, s: String?): Short { saw("S", i, j, f, d, s); return (-i * 100).toShort() }
  open fun mI(i: Int, j: Long, f: Float, d: Double, s: String?): Int { saw("I", i, j, f, d, s); return -i }
  open fun mJ(i: Int, j: Long, f: Float, d: Double, s: String?): Long { saw("J", i, j, f, d, s); return -j }
  open fun mF(i: Int, j: Long, f: Float, d: Double, s: String?): Float { saw("F", i, j, f, d, s); return -f }
  open fun mD(i: Int, j: Long, f: Float, d: Double, s: String?): Double { saw("D", i, j, f, d, s); return -d }
  open fun mL(i: Int, j: Long, f: Float, d: Double, s: String?): Any? { saw("L", i, j, f, d, s); return "<$s>" }

  companion object {
    @JvmField var seen = ""

    @JvmStatic fun last() = seen

    private fun saw(t: String, i: Int, j: Long, f: Float, d: Double, s: String?) { seen = "$t static $i $j $f $d $s" }

    @JvmStatic fun sV(i: Int, j: Long, f: Float, d: Double, s: String?) = saw("V", i, j, f, d, s)
    @JvmStatic fun sZ(i: Int, j: Long, f: Float, d: Double, s: String?): Boolean { saw("Z", i, j, f, d, s); return i > 0 }
    @JvmStatic fun sB(i: Int, j: Long, f: Float, d: Double, s: String?): Byte { saw("B", i, j, f, d, s); return (-i).toByte() }
    @JvmStatic fun sC(i: Int, j: Long, f: Float, d: Double, s: String?): Char { saw("C", i, j, f, d, s); return '\uffee' }
    @JvmStatic fun sS(i: Int, j: Long, f: Float, d: Double, s: String?): Short { saw("S", i, j, f, d, s); return (-i * 100).toShort() }
    @JvmStatic fun sI(i: Int, j: Long, f: Float, d: Double, s: String?): Int { saw("I", i, j, f, d, s); return -i }
    @JvmStatic fun sJ(i: Int, j: Long, f: Float, d: Double, s: String?): Long { saw("J", i, j, f, d, s); return -j }
    @JvmStatic fun sF(i: Int, j: Long, f: Float, d: Double, s: String?): Float { saw("F", i, j, f, d, s); return -f }
    @JvmStatic fun sD(i: Int, j: Long, f: Float, d: Double, s: String?): Double { saw("D", i, j, f, d, s); return -d }
    @JvmStatic fun sL(i: Int, j: Long, f: Float, d: Double, s: String?): Any? { saw("L", i, j, f, d, s); return "<$s>" }

    /** More than fit in registers, of every size. */
    @JvmStatic
    fun many(
      z: Boolean, b: Byte, c: Char, s: Short, i: Int, j: Long, f: Float, d: Double, l: String?, z2: Boolean, b2: Byte, c2: Char, s2: Short, i2: Int, j2: Long,
      f2: Float, d2: Double, f3: Float, d3: Double, f4: Float, d4: Double, f5: Float, d5: Double, f6: Float, b3: Byte, l2: String?, z3: Boolean, d6: Double,
    ): String = "$z $b ${c.code} $s $i $j $f $d $l $z2 $b2 ${c2.code} $s2 $i2 $j2 $f2 $d2 $f3 $d3 $f4 $d4 $f5 $d5 $f6 $b3 $l2 $z3 $d6"

    @JvmStatic fun boom(): Int = throw IllegalStateException("from Java")
  }
}

class Child(s: String) : Peer(s) {
  override fun who() = "child"
  override fun mV(i: Int, j: Long, f: Float, d: Double, s: String?) = error("overridden")
  override fun mZ(i: Int, j: Long, f: Float, d: Double, s: String?): Boolean = error("overridden")
  override fun mB(i: Int, j: Long, f: Float, d: Double, s: String?): Byte = error("overridden")
  override fun mC(i: Int, j: Long, f: Float, d: Double, s: String?): Char = error("overridden")
  override fun mS(i: Int, j: Long, f: Float, d: Double, s: String?): Short = error("overridden")
  override fun mI(i: Int, j: Long, f: Float, d: Double, s: String?): Int = error("overridden")
  override fun mJ(i: Int, j: Long, f: Float, d: Double, s: String?): Long = error("overridden")
  override fun mF(i: Int, j: Long, f: Float, d: Double, s: String?): Float = error("overridden")
  override fun mD(i: Int, j: Long, f: Float, d: Double, s: String?): Double = error("overridden")
  override fun mL(i: Int, j: Long, f: Float, d: Double, s: String?): Any? = error("overridden")
}

/** The library's natives. */
object Lib {
  /** One group of tests: what it wrote down. */
  @JvmStatic external fun run(group: String, dir: String): String

  // Registered in JNI_OnLoad, all with the same arguments.
  @JvmStatic external fun inV(z: Boolean, b: Byte, c: Char, s: Short, i: Int, j: Long, f: Float, d: Double, l: String?, z2: Boolean, b2: Byte, c2: Char, s2: Short, i2: Int, j2: Long, f2: Float, d2: Double, f3: Float, d3: Double, f4: Float, d4: Double, f5: Float, d5: Double, f6: Float, b3: Byte, l2: String?, z3: Boolean, d6: Double)
  @JvmStatic external fun inB(z: Boolean, b: Byte, c: Char, s: Short, i: Int, j: Long, f: Float, d: Double, l: String?, z2: Boolean, b2: Byte, c2: Char, s2: Short, i2: Int, j2: Long, f2: Float, d2: Double, f3: Float, d3: Double, f4: Float, d4: Double, f5: Float, d5: Double, f6: Float, b3: Byte, l2: String?, z3: Boolean, d6: Double): Byte
  @JvmStatic external fun inF(z: Boolean, b: Byte, c: Char, s: Short, i: Int, j: Long, f: Float, d: Double, l: String?, z2: Boolean, b2: Byte, c2: Char, s2: Short, i2: Int, j2: Long, f2: Float, d2: Double, f3: Float, d3: Double, f4: Float, d4: Double, f5: Float, d5: Double, f6: Float, b3: Byte, l2: String?, z3: Boolean, d6: Double): Float
  external fun inL(z: Boolean, b: Byte, c: Char, s: Short, i: Int, j: Long, f: Float, d: Double, l: String?, z2: Boolean, b2: Byte, c2: Char, s2: Short, i2: Int, j2: Long, f2: Float, d2: Double, f3: Float, d3: Double, f4: Float, d4: Double, f5: Float, d5: Double, f6: Float, b3: Byte, l2: String?, z3: Boolean, d6: Double): String
  @FastNative @JvmStatic external fun fast(a: Int, b: Long, c: Int, d: Long, e: Int, f: Long, g: Int, h: Long, i: Byte, j: Int, k: Short): Double
  @CriticalNative @JvmStatic external fun critical(a: Int, b: Long, c: Int, d: Long, e: Int, f: Long, g: Int, h: Long, i: Byte, j: Int, k: Short, x: Float): Double

  // Found by name: Java_loadertest_Lib_...
  @JvmStatic external fun named(z: Boolean): Boolean
  @JvmStatic external fun `under_score`(i: Int, s: String): String
  @JvmStatic external fun over(i: Int): Int
  @JvmStatic external fun over(s: String): Int

  // Whose upper bits the library leaves as they are.
  @JvmStatic external fun dirtyZ(): Boolean
  @JvmStatic external fun dirtyB(): Byte
  @JvmStatic external fun dirtyC(): Char
  @JvmStatic external fun dirtyS(): Short

  @JvmStatic external fun nothing(i: Int): Int
}

object Main {
  private fun natives() {
    val l = 0x0123456789abcdefL
    fun args(use: String) = println("in $use ${Lib.run("last", "")}")
    Lib.inV(true, -2, '\uffee', -300, -70000, -l, 1.5f, -2.25, "text", false, -128, 'z', 32767, 1 shl 30, l, 3.5f, 4.5, 5.5f, 6.5, 7.5f, 8.5, 9.5f, 10.5, 11.5f, 127, "é", true, 12.5)
    args("V")
    println(Lib.inB(false, 1, 'a', 2, 3, 4, 5f, 6.0, null, true, 7, 'b', 8, 9, 10, 11f, 12.0, 13f, 14.0, 15f, 16.0, 17f, 18.0, 19f, -20, "x", false, 21.0))
    args("B")
    println(Lib.inF(true, 1, 'a', 2, 3, 4, 5f, 6.0, null, true, 7, 'b', 8, 9, 10, 11f, 12.0, 13f, 14.0, 15f, 16.0, 17f, 18.0, 19f, -20, "x", false, 21.0))
    args("F")
    println("in L " + Lib.inL(true, 1, 'a', 2, 3, 4, 5f, 6.0, null, true, 7, 'b', 8, 9, 10, 11f, 12.0, 13f, 14.0, 15f, 16.0, 17f, 18.0, 19f, -20, "x", false, 21.0))
    println("fast ${Lib.fast(1, 2, 3, 4, 5, 6, 7, 8, -9, 10, -11)} critical ${Lib.critical(1, 2, 3, 4, 5, 6, 7, 8, -9, 10, -11, 0.5f)}")
    println("named ${Lib.named(true)} ${Lib.named(false)} ${Lib.under_score(7, "a")} ${Lib.over(20)} ${Lib.over("four")}")
    println("dirty ${Lib.dirtyZ()} ${Lib.dirtyB()} ${Lib.dirtyC().code} ${Lib.dirtyS()}")
  }

  @JvmStatic
  fun main(args: Array<String>) {
    System.loadLibrary("loadertest")
    val dir = args[0]
    for (group in args[1].split(',')) {
      println("== $group")
      try {
        if (group == "natives") natives() else print(Lib.run(group, dir))
      } catch (t: Throwable) {
        println("threw $t")
      }
    }
    if (args.size > 2) {
      var x = 0
      val n = args[2].toInt()
      for (round in 1..3) {
        val at = System.nanoTime()
        for (i in 0 until n) x = Lib.nothing(x)
        System.err.println("time: a native call ${(System.nanoTime() - at) / n} ns")
      }
    }
    println("== end")
  }
}
