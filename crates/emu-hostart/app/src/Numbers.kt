// Android's numbers for errors, signals, options and flags on a Mac: the runtime there has the Mac's, and an app compares
// with Android's and hands them to its own libraries.
package simee.host

import android.system.ErrnoException
import android.system.OsConstants

/** Names of `OsConstants` with what they are on Android's arm64, as "NAME number, ...". */
private fun of(text: String): List<Pair<String, Int>> {
  // Every start of an app reads them all, so with the runtime's own compiled code.
  val words = java.util.StringTokenizer(text, " ,\n")
  return List(words.countTokens() / 2) { words.nextToken() to words.nextToken().toInt() }
}

private val ERRORS =
  of(
    """
    E2BIG 7, EACCES 13, EADDRINUSE 98, EADDRNOTAVAIL 99, EAFNOSUPPORT 97, EAGAIN 11, EALREADY 114, EBADF 9, EBADMSG 74, EBUSY 16, ECANCELED 125,
    ECHILD 10, ECONNABORTED 103, ECONNREFUSED 111, ECONNRESET 104, EDEADLK 35, EDESTADDRREQ 89, EDOM 33, EDQUOT 122, EEXIST 17, EFAULT 14, EFBIG 27,
    EHOSTUNREACH 113, EIDRM 43, EILSEQ 84, EINPROGRESS 115, EINTR 4, EINVAL 22, EIO 5, EISCONN 106, EISDIR 21, ELOOP 40, EMFILE 24, EMLINK 31,
    EMSGSIZE 90, EMULTIHOP 72, ENAMETOOLONG 36, ENETDOWN 100, ENETRESET 102, ENETUNREACH 101, ENFILE 23, ENOBUFS 105, ENODATA 61, ENODEV 19,
    ENOENT 2, ENOEXEC 8, ENOLCK 37, ENOLINK 67, ENOMEM 12, ENOMSG 42, ENONET 64, ENOPROTOOPT 92, ENOSPC 28, ENOSR 63, ENOSTR 60, ENOSYS 38,
    ENOTCONN 107, ENOTDIR 20, ENOTEMPTY 39, ENOTSOCK 88, ENOTSUP 95, ENOTTY 25, ENXIO 6, EOPNOTSUPP 95, EOVERFLOW 75, EPERM 1, EPIPE 32, EPROTO 71,
    EPROTONOSUPPORT 93, EPROTOTYPE 91, ERANGE 34, EROFS 30, ESPIPE 29, ESRCH 3, ESTALE 116, ETIME 62, ETIMEDOUT 110, ETXTBSY 26, EUSERS 87, EXDEV 18
    """
  )

/** Errors `OsConstants` has no name for: the Mac's number and Android's. */
private val OTHER_ERRORS = mapOf(44 to 94, 46 to 96, 58 to 108, 59 to 109, 64 to 112, 71 to 66)

/** Those of several bits before those of one of them. */
private val OPENING = of("O_SYNC 1052672, O_DSYNC 4096, O_CREAT 64, O_EXCL 128, O_NOCTTY 256, O_TRUNC 512, O_APPEND 1024, O_NONBLOCK 2048, O_NOFOLLOW 32768, O_CLOEXEC 524288")

private val SIGNALS =
  of(
    """
    SIGABRT 6, SIGALRM 14, SIGBUS 7, SIGCHLD 17, SIGCONT 18, SIGFPE 8, SIGHUP 1, SIGILL 4, SIGINT 2, SIGIO 29, SIGKILL 9, SIGPIPE 13, SIGPROF 27,
    SIGQUIT 3, SIGSEGV 11, SIGSTOP 19, SIGSYS 31, SIGTERM 15, SIGTRAP 5, SIGTSTP 20, SIGTTIN 21, SIGTTOU 22, SIGURG 23, SIGUSR1 10, SIGUSR2 12,
    SIGVTALRM 26, SIGWINCH 28, SIGXCPU 24, SIGXFSZ 25
    """
  )

private val COMMANDS = of("F_DUPFD 0, F_DUPFD_CLOEXEC 1030, F_GETFD 1, F_GETFL 3, F_GETOWN 9, F_SETFD 2, F_SETFL 4, F_SETOWN 8, F_GETLK 5, F_GETLK64 5, F_SETLK 6, F_SETLK64 6, F_SETLKW 7, F_SETLKW64 7")

private val LOCKS = of("F_RDLCK 0, F_WRLCK 1, F_UNLCK 2")

private val MAPPING = of("MAP_SHARED 1, MAP_PRIVATE 2, MAP_FIXED 16, MAP_ANONYMOUS 32")

private val WRITING = of("MS_ASYNC 1, MS_INVALIDATE 2, MS_SYNC 4")

private val ADVICE = of("MADV_NORMAL 0, MADV_RANDOM 1, MADV_SEQUENTIAL 2, MADV_WILLNEED 3, MADV_DONTNEED 4, MADV_FREE 8, MADV_PAGEOUT 21")

private val SOCKET =
  of(
    """
    SO_BINDTODEVICE 25, SO_BROADCAST 6, SO_DEBUG 1, SO_DONTROUTE 5, SO_ERROR 4, SO_KEEPALIVE 9, SO_LINGER 13, SO_OOBINLINE 10, SO_RCVBUF 8,
    SO_RCVLOWAT 18, SO_RCVTIMEO 20, SO_REUSEADDR 2, SO_SNDBUF 7, SO_SNDLOWAT 19, SO_SNDTIMEO 21, SO_TYPE 3
    """
  )

private val GROUPS = of("MCAST_JOIN_GROUP 42, MCAST_LEAVE_GROUP 45, MCAST_JOIN_SOURCE_GROUP 46, MCAST_LEAVE_SOURCE_GROUP 47, MCAST_BLOCK_SOURCE 43, MCAST_UNBLOCK_SOURCE 44")

private val IP = of("IP_MULTICAST_IF 32, IP_MULTICAST_LOOP 34, IP_MULTICAST_TTL 33, IP_RECVTOS 13, IP_TOS 1, IP_TTL 2")

private val IPV6 =
  of("IPV6_CHECKSUM 7, IPV6_MULTICAST_HOPS 18, IPV6_MULTICAST_IF 17, IPV6_MULTICAST_LOOP 19, IPV6_RECVTCLASS 66, IPV6_TCLASS 67, IPV6_UNICAST_HOPS 16, IPV6_V6ONLY 26")

private val MESSAGES = of("MSG_CTRUNC 8, MSG_DONTROUTE 4, MSG_EOR 128, MSG_OOB 1, MSG_PEEK 2, MSG_TRUNC 32, MSG_WAITALL 256")

private val POLLING = of("POLLERR 8, POLLHUP 16, POLLIN 1, POLLNVAL 32, POLLOUT 4, POLLPRI 2, POLLRDBAND 128, POLLRDNORM 64, POLLWRBAND 512, POLLWRNORM 256")

private val WAITING = of("WNOHANG 1, WUNTRACED 2, WCONTINUED 8")

private val ATTRIBUTES = of("XATTR_CREATE 1, XATTR_REPLACE 2")

private val NAMING = of("AI_ADDRCONFIG 1024, AI_ALL 256, AI_CANONNAME 2, AI_NUMERICHOST 4, AI_NUMERICSERV 8, AI_PASSIVE 1, AI_V4MAPPED 2048")

private val INTERFACE = of("SIOCGIFADDR 35093, SIOCGIFBRDADDR 35097, SIOCGIFDSTADDR 35095, SIOCGIFNETMASK 35099")

private val WAITING_BYTES = of("FIONREAD 21531, TIOCOUTQ 21521")

private val LIMITS = of("RLIMIT_NOFILE 7")

private val SYSTEM =
  of(
    """
    _SC_2_CHAR_TERM 16, _SC_2_C_BIND 13, _SC_2_C_DEV 14, _SC_2_C_VERSION 15, _SC_2_FORT_DEV 17, _SC_2_FORT_RUN 18, _SC_2_LOCALEDEF 19,
    _SC_2_SW_DEV 20, _SC_2_UPE 21, _SC_2_VERSION 22, _SC_AIO_LISTIO_MAX 46, _SC_AIO_MAX 47, _SC_AIO_PRIO_DELTA_MAX 48, _SC_ARG_MAX 0,
    _SC_ASYNCHRONOUS_IO 57, _SC_ATEXIT_MAX 37, _SC_AVPHYS_PAGES 99, _SC_BC_BASE_MAX 1, _SC_BC_DIM_MAX 2, _SC_BC_SCALE_MAX 3, _SC_BC_STRING_MAX 4,
    _SC_CHILD_MAX 5, _SC_CLK_TCK 6, _SC_COLL_WEIGHTS_MAX 7, _SC_DELAYTIMER_MAX 49, _SC_EXPR_NEST_MAX 8, _SC_FSYNC 58, _SC_GETGR_R_SIZE_MAX 71,
    _SC_GETPW_R_SIZE_MAX 72, _SC_IOV_MAX 38, _SC_JOB_CONTROL 23, _SC_LINE_MAX 9, _SC_LOGIN_NAME_MAX 73, _SC_MAPPED_FILES 59, _SC_MEMLOCK 60,
    _SC_MEMLOCK_RANGE 61, _SC_MEMORY_PROTECTION 62, _SC_MESSAGE_PASSING 63, _SC_MQ_OPEN_MAX 50, _SC_MQ_PRIO_MAX 51, _SC_NGROUPS_MAX 10,
    _SC_NPROCESSORS_CONF 96, _SC_NPROCESSORS_ONLN 97, _SC_OPEN_MAX 11, _SC_PAGESIZE 39, _SC_PAGE_SIZE 40, _SC_PASS_MAX 12, _SC_PHYS_PAGES 98,
    _SC_PRIORITIZED_IO 64, _SC_PRIORITY_SCHEDULING 65, _SC_REALTIME_SIGNALS 66, _SC_RE_DUP_MAX 26, _SC_RTSIG_MAX 52, _SC_SAVED_IDS 24,
    _SC_SEMAPHORES 67, _SC_SEM_NSEMS_MAX 53, _SC_SEM_VALUE_MAX 54, _SC_SHARED_MEMORY_OBJECTS 68, _SC_SIGQUEUE_MAX 55, _SC_STREAM_MAX 27,
    _SC_SYNCHRONIZED_IO 69, _SC_THREADS 79, _SC_THREAD_ATTR_STACKADDR 80, _SC_THREAD_ATTR_STACKSIZE 81, _SC_THREAD_DESTRUCTOR_ITERATIONS 74,
    _SC_THREAD_KEYS_MAX 75, _SC_THREAD_PRIORITY_SCHEDULING 82, _SC_THREAD_PRIO_INHERIT 83, _SC_THREAD_PRIO_PROTECT 84, _SC_THREAD_SAFE_FUNCTIONS 85,
    _SC_THREAD_STACK_MIN 76, _SC_THREAD_THREADS_MAX 77, _SC_TIMERS 70, _SC_TIMER_MAX 56, _SC_TTY_NAME_MAX 78, _SC_TZNAME_MAX 28, _SC_VERSION 25,
    _SC_XBS5_ILP32_OFF32 42, _SC_XBS5_ILP32_OFFBIG 43, _SC_XBS5_LP64_OFF64 44, _SC_XBS5_LPBIG_OFFBIG 45, _SC_XOPEN_CRYPT 29, _SC_XOPEN_ENH_I18N 30,
    _SC_XOPEN_LEGACY 36, _SC_XOPEN_REALTIME 34, _SC_XOPEN_REALTIME_THREADS 35, _SC_XOPEN_SHM 31, _SC_XOPEN_UNIX 41, _SC_XOPEN_VERSION 32,
    _SC_XOPEN_XCU_VERSION 33
    """
  )

/** POLLERR, POLLHUP and POLLNVAL, told unasked. Of the others only those asked for: a Mac has one number for two of them. */
private const val ALWAYS = 0x38

/** O_LARGEFILE, which changes nothing on a 64-bit system, and O_DIRECT, which a Mac has no flag for. */
private const val NO_FLAGS = 0x3_0000

/**
 * The Mac's system calls, [os], with Android's numbers in what they take, return and fail with. Making one gives
 * `OsConstants` the same numbers. A number a Mac has nothing for is refused, never passed on. AF_INET6 stays the Mac's:
 * the runtime's own code reads it in every address.
 */
class Numbers(private val os: libcore.io.Os) : libcore.io.ForwardingOs(os) {
  /** Android's numbers and the Mac's. */
  private class Table(names: List<Pair<String, Int>>, vararg more: Pair<Int, Int>) {
    val both: List<Pair<Int, Int>> = names.map { (name, number) -> number to field(OsConstants::class.java, name).getInt(null) } + more
    val hosts: Map<Int, Int> = both.asReversed().toMap()
    val androids: Map<Int, Int> = both.asReversed().associate { (android, host) -> host to android }
  }

  private val errors = Table(ERRORS).androids + OTHER_ERRORS
  private val opening = Table(OPENING)
  private val signals = Table(SIGNALS, 0 to 0)
  private val commands = Table(COMMANDS)
  // MAP_NORESERVE and MAP_POPULATE.
  private val mapping = Table(MAPPING, 0x4000 to 0x40, 0x8000 to 0)
  private val writing = Table(WRITING)
  private val advice = Table(ADVICE)
  // Seconds, as Linux counts them: the Mac's SO_LINGER is in another unit. SO_PROTOCOL and SO_DOMAIN the runtime answers itself.
  private val socket = Table(SOCKET.filter { it.first != "SO_LINGER" }, 13 to 0x1080, 38 to 38, 39 to 39)
  private val ip = Table(IP + GROUPS)
  private val ipv6 = Table(IPV6 + GROUPS)
  // MSG_DONTWAIT and MSG_NOSIGNAL.
  private val messages = Table(MESSAGES, 0x40 to 0x80, 0x4000 to 0)
  private val polling = Table(POLLING)
  private val waiting = Table(WAITING)
  private val attributes = Table(ATTRIBUTES)
  private val naming = Table(NAMING)
  private val interfaces = Table(INTERFACE)
  private val bytes = Table(WAITING_BYTES)
  private val limits = Table(LIMITS)
  private val system = Table(SYSTEM)
  private val sockets = OsConstants.SOL_SOCKET
  private val multicast = OsConstants.IFF_MULTICAST

  init {
    // The runtime's own files, whose native code answers with the Mac's numbers, keep those.
    Class.forName("sun.nio.fs.UnixConstants")
    // Reflection refuses a constant. ART keeps a class's static fields in the class object, at the offset its Field has.
    val memory = unsafe
    val offset = method(java.lang.reflect.Field::class.java, "getOffset", 0)
    val all =
      listOf(ERRORS, OPENING, SIGNALS, COMMANDS, LOCKS, MAPPING, WRITING, ADVICE, SOCKET, GROUPS, IP, IPV6, MESSAGES, POLLING, WAITING, ATTRIBUTES, NAMING, INTERFACE, WAITING_BYTES, LIMITS, SYSTEM)
    for ((name, number) in all.flatten() + of("SOL_SOCKET 1, IFF_MULTICAST 4096, O_DIRECT 65536, WSTOPPED 2, WNOWAIT 16777216")) {
      val constant = field(OsConstants::class.java, name)
      memory.putInt(OsConstants::class.java, (offset.invoke(constant) as Int).toLong(), number)
      check(constant.getInt(null) == number) { "OsConstants.$name was not changed" }
    }
  }

  /** Android's number of one of the Mac's errors. */
  private fun error(host: Int): Int = errors[host] ?: if (host < 35) host else OsConstants.EIO

  private val errno = field(ErrnoException::class.java, "errno")

  /** What [call] answers, or its failure with Android's number. */
  private inline fun <T> said(call: () -> T): T =
    try {
      call()
    } catch (e: ErrnoException) {
      errno.setInt(e, error(e.errno))
      throw e
    }

  private fun refuse(call: String, what: String, number: Int, error: Int = OsConstants.EINVAL): Nothing =
    throw ErrnoException("$call: $what 0x${number.toString(16)} is not supported on the host", error)

  private fun Table.one(number: Int, call: String, what: String): Int = hosts[number] ?: refuse(call, what, number)

  private fun Table.flags(flags: Int, call: String): Int {
    var left = flags
    var out = 0
    for ((android, host) in both) {
      if (left and android == android) {
        left = left and android.inv()
        out = out or host
      }
    }
    if (left != 0) refuse(call, "the flag", left)
    return out
  }

  private fun Table.back(flags: Int): Int = both.fold(0) { all, (android, host) -> if (host != 0 && flags and host == host) all or android else all }

  private fun toHost(flags: Int, call: String): Int =
    (flags and OsConstants.O_ACCMODE) or opening.flags(flags and OsConstants.O_ACCMODE.inv() and NO_FLAGS.inv(), call)

  /** The Mac's level and name of a socket's option. */
  private fun option(level: Int, option: Int): Pair<Int, Int> {
    val table =
      when (level) {
        1 -> socket
        OsConstants.IPPROTO_IP -> ip
        OsConstants.IPPROTO_IPV6 -> ipv6
        else -> null
      }
    // TCP_NODELAY is the same.
    val host = if (level == OsConstants.IPPROTO_TCP && option == OsConstants.TCP_NODELAY) option else table?.hosts?.get(option)
    return (if (level == 1) sockets else level) to (host ?: refuse("sockopt", "the option", option, OsConstants.ENOPROTOOPT))
  }

  override fun open(path: String?, flags: Int, mode: Int): java.io.FileDescriptor {
    val host = toHost(flags, "open")
    return said { os.open(path, host, mode) }
  }

  override fun pipe2(flags: Int): Array<java.io.FileDescriptor> {
    val host = toHost(flags, "pipe2")
    return said { os.pipe2(host) }
  }

  override fun fcntlInt(fd: java.io.FileDescriptor?, cmd: Int, arg: Int): Int {
    val (command, value) = commands.one(cmd, "fcntl", "the command") to if (cmd == OsConstants.F_SETFL) toHost(arg, "fcntl") else arg
    return said { os.fcntlInt(fd, command, value) }
  }

  override fun fcntlVoid(fd: java.io.FileDescriptor?, cmd: Int): Int {
    val command = commands.one(cmd, "fcntl", "the command")
    val answer = said { os.fcntlVoid(fd, command) }
    return if (cmd == OsConstants.F_GETFL) (answer and OsConstants.O_ACCMODE) or opening.back(answer) else answer
  }

  override fun kill(pid: Int, signal: Int) {
    val host = signals.one(signal, "kill", "the signal")
    said { os.kill(pid, host) }
  }

  override fun strsignal(signal: Int): String? = os.strsignal(signals.hosts[signal] ?: signal)

  override fun strerror(errno: Int): String? = os.strerror(errors.entries.firstOrNull { it.value == errno }?.key ?: errno)

  override fun waitpid(pid: Int, status: android.system.Int32Ref?, options: Int): Int {
    val host = waiting.flags(options, "waitpid")
    val answer = said { os.waitpid(pid, status, host) }
    if (status != null && answer > 0) {
      val it = status.value
      val ended = it and 0x7f
      // The signal is in the lower bits of one that ended by it, and above 0x7f of one that stopped.
      if (ended == 0x7f) status.value = 0x7f or ((signals.androids[it shr 8 and 0xff] ?: 0) shl 8)
      else if (ended != 0) status.value = (it and 0x7f.inv()) or (signals.androids[ended] ?: ended)
    }
    return answer
  }

  override fun mmap(address: Long, byteCount: Long, prot: Int, flags: Int, fd: java.io.FileDescriptor?, offset: Long): Long {
    val host = mapping.flags(flags, "mmap")
    return said { os.mmap(address, byteCount, prot, host, fd, offset) }
  }

  override fun msync(address: Long, byteCount: Long, flags: Int) {
    val host = writing.flags(flags, "msync")
    said { os.msync(address, byteCount, host) }
  }

  override fun madvise(address: Long, byteCount: Long, advice: Int) {
    val host = this.advice.one(advice, "madvise", "the advice")
    said { os.madvise(address, byteCount, host) }
  }

  override fun recvfrom(fd: java.io.FileDescriptor?, buffer: java.nio.ByteBuffer?, flags: Int, from: java.net.InetSocketAddress?): Int {
    val host = messages.flags(flags, "recvfrom")
    return said { os.recvfrom(fd, buffer, host, from) }
  }

  override fun recvfrom(fd: java.io.FileDescriptor?, bytes: ByteArray?, at: Int, count: Int, flags: Int, from: java.net.InetSocketAddress?): Int {
    val host = messages.flags(flags, "recvfrom")
    return said { os.recvfrom(fd, bytes, at, count, host, from) }
  }

  /** What goes with a message, whose level is a socket's option's. */
  private fun levels(message: android.system.StructMsghdr?, from: Int, to: Int) {
    val all = message?.msg_control ?: return
    message.msg_control = Array(all.size) { i -> all[i].let { if (it.cmsg_level == from) android.system.StructCmsghdr(to, it.cmsg_type, it.cmsg_data) else it } }
  }

  override fun recvmsg(fd: java.io.FileDescriptor?, msg: android.system.StructMsghdr?, flags: Int): Int {
    val host = messages.flags(flags, "recvmsg")
    val answer = said { os.recvmsg(fd, msg, host) }
    if (msg != null) msg.msg_flags = messages.back(msg.msg_flags)
    levels(msg, sockets, 1)
    return answer
  }

  override fun sendmsg(fd: java.io.FileDescriptor?, msg: android.system.StructMsghdr?, flags: Int): Int {
    val host = messages.flags(flags, "sendmsg")
    val given = msg?.msg_control
    levels(msg, 1, sockets)
    try {
      return said { os.sendmsg(fd, msg, host) }
    } finally {
      msg?.msg_control = given
    }
  }

  override fun sendto(fd: java.io.FileDescriptor?, buffer: java.nio.ByteBuffer?, flags: Int, to: java.net.InetAddress?, port: Int): Int {
    val host = messages.flags(flags, "sendto")
    return said { os.sendto(fd, buffer, host, to, port) }
  }

  override fun sendto(fd: java.io.FileDescriptor?, bytes: ByteArray?, at: Int, count: Int, flags: Int, to: java.net.InetAddress?, port: Int): Int {
    val host = messages.flags(flags, "sendto")
    return said { os.sendto(fd, bytes, at, count, host, to, port) }
  }

  override fun sendto(fd: java.io.FileDescriptor?, bytes: ByteArray?, at: Int, count: Int, flags: Int, to: java.net.SocketAddress?): Int {
    val host = messages.flags(flags, "sendto")
    return said { os.sendto(fd, bytes, at, count, host, to) }
  }

  override fun setxattr(path: String?, name: String?, value: ByteArray?, flags: Int) {
    val host = attributes.flags(flags, "setxattr")
    said { os.setxattr(path, name, value, host) }
  }

  /** A name the Mac has none for is unknown, as one of a later Android's. */
  override fun sysconf(name: Int): Long = said { os.sysconf(system.hosts[name] ?: -1) }

  override fun ioctlInt(fd: java.io.FileDescriptor?, cmd: Int): Int {
    val host = bytes.one(cmd, "ioctl", "the command")
    return said { os.ioctlInt(fd, host) }
  }

  override fun ioctlInetAddress(fd: java.io.FileDescriptor?, cmd: Int, name: String?): java.net.InetAddress? {
    val host = interfaces.one(cmd, "ioctl", "the command")
    return said { os.ioctlInetAddress(fd, host, name) }
  }

  override fun ioctlFlags(fd: java.io.FileDescriptor?, name: String?): Int {
    val answer = said { os.ioctlFlags(fd, name) }
    return if (answer and multicast != 0) (answer and multicast.inv()) or OsConstants.IFF_MULTICAST else answer and OsConstants.IFF_MULTICAST.inv()
  }

  override fun getrlimit(resource: Int): android.system.StructRlimit? {
    val host = limits.one(resource, "getrlimit", "the resource")
    return said { os.getrlimit(host) }
  }

  override fun poll(fds: Array<android.system.StructPollfd?>?, timeoutMs: Int): Int {
    val given = fds?.map { it?.events ?: 0 }
    fds?.forEach { it?.run { events = polling.flags(events.toInt() and 0xffff, "poll").toShort() } }
    try {
      return said { os.poll(fds, timeoutMs) }
    } finally {
      fds?.forEachIndexed { i, fd -> fd?.run { events = given!![i]; revents = (polling.back(revents.toInt() and 0xffff) and (given[i].toInt() or ALWAYS)).toShort() } }
    }
  }

  override fun android_getaddrinfo(node: String?, hints: android.system.StructAddrinfo?, netId: Int): Array<java.net.InetAddress>? {
    val given = hints?.ai_flags ?: return os.android_getaddrinfo(node, hints, netId)
    hints.ai_flags = naming.flags(given, "getaddrinfo")
    try {
      return os.android_getaddrinfo(node, hints, netId)
    } finally {
      hints.ai_flags = given
    }
  }

  // The rest have no numbers of their own, but for a socket's options, and fail with Android's.

  override fun accept(fd: java.io.FileDescriptor?, peerAddress: java.net.SocketAddress?): java.io.FileDescriptor? = said { os.accept(fd, peerAddress) }

  override fun access(path: String?, mode: Int): Boolean = said { os.access(path, mode) }

  override fun bind(fd: java.io.FileDescriptor?, address: java.net.InetAddress?, port: Int) = said { os.bind(fd, address, port) }

  override fun bind(fd: java.io.FileDescriptor?, address: java.net.SocketAddress?) = said { os.bind(fd, address) }

  override fun capget(hdr: android.system.StructCapUserHeader?): Array<android.system.StructCapUserData?>? = said { os.capget(hdr) }

  override fun capset(hdr: android.system.StructCapUserHeader?, data: Array<android.system.StructCapUserData?>?) = said { os.capset(hdr, data) }

  override fun chmod(path: String?, mode: Int) = said { os.chmod(path, mode) }

  override fun chown(path: String?, uid: Int, gid: Int) = said { os.chown(path, uid, gid) }

  override fun close(fd: java.io.FileDescriptor?) = said { os.close(fd) }

  override fun connect(fd: java.io.FileDescriptor?, address: java.net.InetAddress?, port: Int) = said { os.connect(fd, address, port) }

  override fun connect(fd: java.io.FileDescriptor?, address: java.net.SocketAddress?) = said { os.connect(fd, address) }

  override fun dup(oldFd: java.io.FileDescriptor?): java.io.FileDescriptor? = said { os.dup(oldFd) }

  override fun dup2(oldFd: java.io.FileDescriptor?, newFd: Int): java.io.FileDescriptor? = said { os.dup2(oldFd, newFd) }

  override fun execv(filename: String?, argv: Array<String?>?) = said { os.execv(filename, argv) }

  override fun execve(filename: String?, argv: Array<String?>?, envp: Array<String?>?) = said { os.execve(filename, argv, envp) }

  override fun fchmod(fd: java.io.FileDescriptor?, mode: Int) = said { os.fchmod(fd, mode) }

  override fun fchown(fd: java.io.FileDescriptor?, uid: Int, gid: Int) = said { os.fchown(fd, uid, gid) }

  override fun fdatasync(fd: java.io.FileDescriptor?) = said { os.fdatasync(fd) }

  override fun fstat(fd: java.io.FileDescriptor?): android.system.StructStat? = said { os.fstat(fd) }

  override fun fstatvfs(fd: java.io.FileDescriptor?): android.system.StructStatVfs? = said { os.fstatvfs(fd) }

  override fun fsync(fd: java.io.FileDescriptor?) = said { os.fsync(fd) }

  override fun ftruncate(fd: java.io.FileDescriptor?, length: Long) = said { os.ftruncate(fd, length) }

  override fun getpeername(fd: java.io.FileDescriptor?): java.net.SocketAddress? = said { os.getpeername(fd) }

  override fun getpgid(pid: Int): Int = said { os.getpgid(pid) }

  override fun getpwnam(name: String?): android.system.StructPasswd? = said { os.getpwnam(name) }

  override fun getpwuid(uid: Int): android.system.StructPasswd? = said { os.getpwuid(uid) }

  override fun getsockname(fd: java.io.FileDescriptor?): java.net.SocketAddress? = said { os.getsockname(fd) }

  override fun getsockoptByte(fd: java.io.FileDescriptor?, level: Int, option: Int): Int {
    val at = option(level, option)
    return said { os.getsockoptByte(fd, at.first, at.second) }
  }

  override fun getsockoptInAddr(fd: java.io.FileDescriptor?, level: Int, option: Int): java.net.InetAddress? {
    val at = option(level, option)
    return said { os.getsockoptInAddr(fd, at.first, at.second) }
  }

  override fun getsockoptInt(fd: java.io.FileDescriptor?, level: Int, option: Int): Int {
    val at = option(level, option)
    val value = said { os.getsockoptInt(fd, at.first, at.second) }
    return if (level == 1 && option == 4 && value != 0) error(value) else value
  }

  override fun getsockoptLinger(fd: java.io.FileDescriptor?, level: Int, option: Int): android.system.StructLinger? {
    val at = option(level, option)
    return said { os.getsockoptLinger(fd, at.first, at.second) }
  }

  override fun getsockoptTimeval(fd: java.io.FileDescriptor?, level: Int, option: Int): android.system.StructTimeval? {
    val at = option(level, option)
    return said { os.getsockoptTimeval(fd, at.first, at.second) }
  }

  override fun getsockoptUcred(fd: java.io.FileDescriptor?, level: Int, option: Int): android.system.StructUcred? {
    val at = option(level, option)
    return said { os.getsockoptUcred(fd, at.first, at.second) }
  }

  override fun getxattr(path: String?, name: String?): ByteArray? = said { os.getxattr(path, name) }

  override fun getifaddrs(): Array<android.system.StructIfaddrs?>? = said { os.getifaddrs() }

  override fun ioctlMTU(fd: java.io.FileDescriptor?, interfaceName: String?): Int = said { os.ioctlMTU(fd, interfaceName) }

  override fun lchown(path: String?, uid: Int, gid: Int) = said { os.lchown(path, uid, gid) }

  override fun link(oldPath: String?, newPath: String?) = said { os.link(oldPath, newPath) }

  override fun listen(fd: java.io.FileDescriptor?, backlog: Int) = said { os.listen(fd, backlog) }

  override fun listxattr(path: String?): Array<String?>? = said { os.listxattr(path) }

  override fun lseek(fd: java.io.FileDescriptor?, offset: Long, whence: Int): Long = said { os.lseek(fd, offset, whence) }

  override fun lstat(path: String?): android.system.StructStat? = said { os.lstat(path) }

  override fun memfd_create(name: String?, flags: Int): java.io.FileDescriptor? = said { os.memfd_create(name, flags) }

  override fun mincore(address: Long, byteCount: Long, vector: ByteArray?) = said { os.mincore(address, byteCount, vector) }

  override fun mkdir(path: String?, mode: Int) = said { os.mkdir(path, mode) }

  override fun mkfifo(path: String?, mode: Int) = said { os.mkfifo(path, mode) }

  override fun mlock(address: Long, byteCount: Long) = said { os.mlock(address, byteCount) }

  override fun munlock(address: Long, byteCount: Long) = said { os.munlock(address, byteCount) }

  override fun munmap(address: Long, byteCount: Long) = said { os.munmap(address, byteCount) }

  override fun posix_fallocate(fd: java.io.FileDescriptor?, offset: Long, length: Long) = said { os.posix_fallocate(fd, offset, length) }

  override fun prctl(option: Int, arg2: Long, arg3: Long, arg4: Long, arg5: Long): Int = said { os.prctl(option, arg2, arg3, arg4, arg5) }

  override fun pread(fd: java.io.FileDescriptor?, buffer: java.nio.ByteBuffer?, offset: Long): Int = said { os.pread(fd, buffer, offset) }

  override fun pread(fd: java.io.FileDescriptor?, bytes: ByteArray?, byteOffset: Int, byteCount: Int, offset: Long): Int = said { os.pread(fd, bytes, byteOffset, byteCount, offset) }

  override fun pwrite(fd: java.io.FileDescriptor?, buffer: java.nio.ByteBuffer?, offset: Long): Int = said { os.pwrite(fd, buffer, offset) }

  override fun pwrite(fd: java.io.FileDescriptor?, bytes: ByteArray?, byteOffset: Int, byteCount: Int, offset: Long): Int = said { os.pwrite(fd, bytes, byteOffset, byteCount, offset) }

  override fun read(fd: java.io.FileDescriptor?, buffer: java.nio.ByteBuffer?): Int = said { os.read(fd, buffer) }

  override fun read(fd: java.io.FileDescriptor?, bytes: ByteArray?, byteOffset: Int, byteCount: Int): Int = said { os.read(fd, bytes, byteOffset, byteCount) }

  override fun readlink(path: String?): String? = said { os.readlink(path) }

  override fun realpath(path: String?): String? = said { os.realpath(path) }

  override fun readv(fd: java.io.FileDescriptor?, buffers: Array<Any?>?, offsets: IntArray?, byteCounts: IntArray?): Int = said { os.readv(fd, buffers, offsets, byteCounts) }

  override fun remove(path: String?) = said { os.remove(path) }

  override fun removexattr(path: String?, name: String?) = said { os.removexattr(path, name) }

  override fun rename(oldPath: String?, newPath: String?) = said { os.rename(oldPath, newPath) }

  override fun sendfile(outFd: java.io.FileDescriptor?, inFd: java.io.FileDescriptor?, offset: android.system.Int64Ref?, byteCount: Long): Long = said { os.sendfile(outFd, inFd, offset, byteCount) }

  override fun setegid(egid: Int) = said { os.setegid(egid) }

  override fun setenv(name: String?, value: String?, overwrite: Boolean) = said { os.setenv(name, value, overwrite) }

  override fun seteuid(euid: Int) = said { os.seteuid(euid) }

  override fun setgid(gid: Int) = said { os.setgid(gid) }

  override fun setpgid(pid: Int, pgid: Int) = said { os.setpgid(pid, pgid) }

  override fun setregid(rgid: Int, egid: Int) = said { os.setregid(rgid, egid) }

  override fun setreuid(ruid: Int, euid: Int) = said { os.setreuid(ruid, euid) }

  override fun setsid(): Int = said { os.setsid() }

  override fun setsockoptByte(fd: java.io.FileDescriptor?, level: Int, option: Int, value: Int) {
    val at = option(level, option)
    said { os.setsockoptByte(fd, at.first, at.second, value) }
  }

  override fun setsockoptIfreq(fd: java.io.FileDescriptor?, level: Int, option: Int, value: String?) {
    val at = option(level, option)
    said { os.setsockoptIfreq(fd, at.first, at.second, value) }
  }

  override fun setsockoptInt(fd: java.io.FileDescriptor?, level: Int, option: Int, value: Int) {
    val at = option(level, option)
    said { os.setsockoptInt(fd, at.first, at.second, value) }
  }

  override fun setsockoptIpMreqn(fd: java.io.FileDescriptor?, level: Int, option: Int, value: Int) {
    val at = option(level, option)
    said { os.setsockoptIpMreqn(fd, at.first, at.second, value) }
  }

  override fun setsockoptGroupReq(fd: java.io.FileDescriptor?, level: Int, option: Int, value: android.system.StructGroupReq?) {
    val at = option(level, option)
    said { os.setsockoptGroupReq(fd, at.first, at.second, value) }
  }

  override fun setsockoptLinger(fd: java.io.FileDescriptor?, level: Int, option: Int, value: android.system.StructLinger?) {
    val at = option(level, option)
    said { os.setsockoptLinger(fd, at.first, at.second, value) }
  }

  override fun setsockoptTimeval(fd: java.io.FileDescriptor?, level: Int, option: Int, value: android.system.StructTimeval?) {
    val at = option(level, option)
    said { os.setsockoptTimeval(fd, at.first, at.second, value) }
  }

  override fun setuid(uid: Int) = said { os.setuid(uid) }

  override fun shutdown(fd: java.io.FileDescriptor?, how: Int) = said { os.shutdown(fd, how) }

  override fun socket(domain: Int, type: Int, protocol: Int): java.io.FileDescriptor? = said { os.socket(domain, type, protocol) }

  override fun socketpair(domain: Int, type: Int, protocol: Int, fd1: java.io.FileDescriptor?, fd2: java.io.FileDescriptor?) = said { os.socketpair(domain, type, protocol, fd1, fd2) }

  override fun splice(fdIn: java.io.FileDescriptor?, offIn: android.system.Int64Ref?, fdOut: java.io.FileDescriptor?, offOut: android.system.Int64Ref?, len: Long, flags: Int): Long = said { os.splice(fdIn, offIn, fdOut, offOut, len, flags) }

  override fun stat(path: String?): android.system.StructStat? = said { os.stat(path) }

  override fun statvfs(path: String?): android.system.StructStatVfs? = said { os.statvfs(path) }

  override fun symlink(oldPath: String?, newPath: String?) = said { os.symlink(oldPath, newPath) }

  override fun tcdrain(fd: java.io.FileDescriptor?) = said { os.tcdrain(fd) }

  override fun tcsendbreak(fd: java.io.FileDescriptor?, duration: Int) = said { os.tcsendbreak(fd, duration) }

  override fun unlink(pathname: String?) = said { os.unlink(pathname) }

  override fun unsetenv(name: String?) = said { os.unsetenv(name) }

  override fun write(fd: java.io.FileDescriptor?, buffer: java.nio.ByteBuffer?): Int = said { os.write(fd, buffer) }

  override fun write(fd: java.io.FileDescriptor?, bytes: ByteArray?, byteOffset: Int, byteCount: Int): Int = said { os.write(fd, bytes, byteOffset, byteCount) }

  override fun writev(fd: java.io.FileDescriptor?, buffers: Array<Any?>?, offsets: IntArray?, byteCounts: IntArray?): Int = said { os.writev(fd, buffers, offsets, byteCounts) }
}
