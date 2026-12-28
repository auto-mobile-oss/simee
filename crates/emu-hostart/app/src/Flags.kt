// How a file is opened, in Android's numbers: the runtime's are the host's, and an app hands them to its own libraries.
package simee.host

import android.system.ErrnoException
import android.system.OsConstants
import java.io.FileDescriptor

/** Android's numbers on arm64 for `OsConstants`' O_ fields, those of several bits before those of one of them. */
private val OPENING =
  listOf(
    "O_SYNC" to 0x10_1000,
    "O_DSYNC" to 0x1000,
    "O_CREAT" to 0x40,
    "O_EXCL" to 0x80,
    "O_NOCTTY" to 0x100,
    "O_TRUNC" to 0x200,
    "O_APPEND" to 0x400,
    "O_NONBLOCK" to 0x800,
    "O_NOFOLLOW" to 0x8000,
    "O_CLOEXEC" to 0x8_0000,
  )

/** O_LARGEFILE, which changes nothing on a 64-bit system. */
private const val LARGE = 0x2_0000

/** System calls whose O_ flags are Android's, over [os], whose flags are the host's. */
open class Flags(os: libcore.io.Os) : libcore.io.ForwardingOs(os) {
  /** Each flag, Android's and the host's. */
  private val both: List<Pair<Int, Int>> = OPENING.map { (name, number) -> number to field(OsConstants::class.java, name).getInt(null) }

  init {
    // Reflection refuses a constant. ART keeps a class's static fields in the class object, at the offset its Field has.
    val memory = field(sun.misc.Unsafe::class.java, "theUnsafe").get(null) as sun.misc.Unsafe
    for ((name, number) in OPENING) {
      val constant = field(OsConstants::class.java, name)
      memory.putInt(OsConstants::class.java, method(java.lang.reflect.Field::class.java, "getOffset", 0).invoke(constant).let { (it as Int).toLong() }, number)
      check(constant.getInt(null) == number) { "OsConstants.$name was not changed" }
    }
  }

  private fun toHost(flags: Int, call: String): Int {
    var left = flags and OsConstants.O_ACCMODE.inv() and LARGE.inv()
    var out = flags and OsConstants.O_ACCMODE
    for ((android, host) in both) {
      if (left and android == android) {
        left = left and android.inv()
        out = out or host
      }
    }
    // The host would take them for others of its own.
    if (left != 0) throw ErrnoException("$call: the flags 0x${left.toString(16)} are not supported on the host", OsConstants.EINVAL)
    return out
  }

  private fun toAndroid(flags: Int): Int {
    var out = flags and OsConstants.O_ACCMODE
    for ((android, host) in both) if (host != 0 && flags and host == host) out = out or android
    return out
  }

  override fun open(path: String?, flags: Int, mode: Int): FileDescriptor = super.open(path, toHost(flags, "open"), mode)

  override fun pipe2(flags: Int): Array<FileDescriptor> = super.pipe2(toHost(flags, "pipe2"))

  override fun fcntlInt(fd: FileDescriptor?, cmd: Int, arg: Int): Int =
    super.fcntlInt(fd, cmd, if (cmd == OsConstants.F_SETFL) toHost(arg, "fcntl") else arg)

  override fun fcntlVoid(fd: FileDescriptor?, cmd: Int): Int =
    super.fcntlVoid(fd, cmd).let { if (cmd == OsConstants.F_GETFL) toAndroid(it) else it }
}
