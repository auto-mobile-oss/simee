// A screen that says which numbers the system's calls take and fail with, and whether they work.
package simee.fixture.broadcasts

import android.app.Activity
import android.os.Bundle
import android.system.ErrnoException
import android.system.Os
import android.system.OsConstants
import android.system.StructPollfd
import android.widget.TextView
import java.io.FileDescriptor

class Numbers : Activity() {
  override fun onCreate(state: Bundle?) {
    super.onCreate(state)
    // Not on the main thread, where Android refuses a network's calls.
    var said = ""
    kotlin.concurrent.thread { said = parts().joinToString("\n") { (name, part) -> "$name: ${runCatching { part() }.getOrElse { it.toString() }}" } }.join()
    setContentView(TextView(this).apply { text = said; textSize = 9f })
  }

  private fun failed(call: () -> Any?): String =
    try {
      "answered ${call()}"
    } catch (e: ErrnoException) {
      "${e.errno} ${OsConstants.errnoName(e.errno)}"
    }

  private fun parts(): List<Pair<String, () -> Any?>> {
    val dir = filesDir
    return listOf(
      // Every constant an app sees, but what is another on a Mac still (AF_INET6) and what a phone counts itself (the last
      // real-time signal). A phone hides the advice on memory.
      "constants" to {
        OsConstants::class.java.fields.filter { !it.name.startsWith("MADV_") && it.name !in setOf("AF_INET6", "SIGRTMIN", "SIGRTMAX", "RLIMIT_RTPRIO") }
          .sortedBy { it.name }.map { "${it.name}=${it.get(null)}" }.also { all -> all.chunked(60).forEach { android.util.Log.i("numbers", it.joinToString(" ")) } }.joinToString(" ").hashCode()
      },
      "none there" to { failed { Os.open("$dir/none", OsConstants.O_RDONLY, 0) } },
      "a directory with a file" to {
        val full = java.io.File(dir, "full").apply { mkdirs(); resolve("one").writeText("1") }
        failed { Os.remove(full.path) }
      },
      "a long name" to { failed { Os.stat("$dir/${"n".repeat(300)}") } },
      "a loop" to {
        java.io.File(dir, "loop").delete()
        Os.symlink("$dir/loop", "$dir/loop")
        failed { Os.stat("$dir/loop") }
      },
      "a pipe" to {
        val (from, to) = Os.pipe()
        Os.fcntlInt(from, OsConstants.F_SETFL, OsConstants.O_NONBLOCK)
        val empty = failed { Os.read(from, ByteArray(4), 0, 4) }
        val poll = StructPollfd().apply { fd = to; events = OsConstants.POLLOUT.toShort() }
        val ready = Os.poll(arrayOf(poll), 0) to poll.revents
        Os.write(to, byteArrayOf(1, 2, 3), 0, 3)
        // What java.io asks how much there is with.
        val there = java.io.FileInputStream(from).available()
        "$empty, $ready, $there, not a socket: ${failed { Os.setsockoptInt(from, OsConstants.SOL_SOCKET, OsConstants.SO_RCVBUF, 40_000) }}"
      },
      "a pair" to {
        val (one, two) = FileDescriptor() to FileDescriptor()
        Os.socketpair(OsConstants.AF_UNIX, OsConstants.SOCK_STREAM, 0, one, two)
        Os.setsockoptInt(one, OsConstants.SOL_SOCKET, OsConstants.SO_RCVBUF, 40_000)
        Os.setsockoptTimeval(one, OsConstants.SOL_SOCKET, OsConstants.SO_RCVTIMEO, android.system.StructTimeval.fromMillis(20))
        val late = failed { Os.recvfrom(one, ByteArray(4), 0, 4, 0, null) }
        Os.write(two, byteArrayOf(5, 6), 0, 2)
        val peeked = Os.recvfrom(one, ByteArray(4), 0, 4, OsConstants.MSG_PEEK, null)
        Os.close(two)
        "$late, $peeked, " +
          "no such option: ${failed { Os.setsockoptInt(one, OsConstants.SOL_SOCKET, 999, 1) }}, gone: ${failed { Os.write(one, ByteArray(1), 0, 1) }}"
      },
      "locks" to {
        val name = java.io.File(dir, "locked")
        java.io.RandomAccessFile(name, "rw").use { f ->
          val lock = f.channel.lock()
          val again = runCatching { f.channel.tryLock() }.exceptionOrNull()?.javaClass?.simpleName
          "${lock.isValid}, $again"
        }
      },
      "memory" to {
        val at = Os.mmap(0, 4096, OsConstants.PROT_READ or OsConstants.PROT_WRITE, OsConstants.MAP_PRIVATE or OsConstants.MAP_ANONYMOUS, null, 0)
        Os.msync(at, 4096, OsConstants.MS_SYNC)
        Os.munmap(at, 4096)
        java.io.RandomAccessFile(java.io.File(dir, "mapped"), "rw").use { f ->
          f.channel.map(java.nio.channels.FileChannel.MapMode.READ_WRITE, 0, 8).apply { putInt(0, 7) }.force()
          "${at != 0L}, ${f.readInt()}, neither shared nor private: ${failed { Os.mmap(0, 4096, OsConstants.PROT_READ, OsConstants.MAP_ANONYMOUS, null, 0) }}"
        }
      },
      "processes" to {
        "${failed { Os.kill(Os.getpid(), 0) }}, no such signal: ${failed { Os.kill(Os.getpid(), 99) }}"
      },
      "the system" to {
        val page = Os.sysconf(OsConstants._SC_PAGESIZE)
        "${page == 4096L || page == 16384L}, ${Os.sysconf(OsConstants._SC_NPROCESSORS_ONLN) > 0}, ${Os.sysconf(OsConstants._SC_CLK_TCK)}, ${failed { Os.sysconf(9999) }}"
      },
      "java.nio" to {
        val here = dir.toPath()
        val full = runCatching { java.nio.file.Files.delete(here.resolve("full")) }.exceptionOrNull()?.javaClass?.simpleName
        val none = runCatching { java.nio.file.Files.size(here.resolve("none")) }.exceptionOrNull()?.javaClass?.simpleName
        val made = here.resolve("made").also { java.nio.file.Files.deleteIfExists(it); java.nio.file.Files.write(it, byteArrayOf(1, 2)) }
        val again = runCatching { java.nio.file.Files.createFile(made) }.exceptionOrNull()?.javaClass?.simpleName
        "$full, $none, $again, ${java.nio.file.Files.size(made)}"
      },
      "java.net" to {
        java.net.DatagramSocket(null as java.net.SocketAddress?).use { it.reuseAddress = true; it.soTimeout = 5; it.receiveBufferSize = 40_000; "${it.reuseAddress}, ${it.soTimeout}, ${it.receiveBufferSize >= 40_000}" }
      },
      "refused" to {
        runCatching { java.net.Socket().use { it.connect(java.net.InetSocketAddress(java.net.InetAddress.getLoopbackAddress(), 1), 500) } }.exceptionOrNull()?.javaClass?.simpleName
      },
    )
  }
}
