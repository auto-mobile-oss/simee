package dev.jasonpearson.automobile.junit

import java.io.ByteArrayOutputStream
import java.io.IOException
import java.net.StandardProtocolFamily
import java.net.UnixDomainSocketAddress
import java.nio.ByteBuffer
import java.nio.channels.ClosedByInterruptException
import java.nio.channels.SocketChannel
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import kotlinx.serialization.SerializationException
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/**
 * simee answered a call with an error; [message] is the server's. [retryable] and [retryAfterMs] are
 * its `error_detail`'s, null when that doesn't say.
 */
internal class SimeeApiException(
  message: String,
  val retryable: Boolean? = null,
  val retryAfterMs: Long? = null,
) : RuntimeException(message)

/** No simee server answered, or the connection to it broke: after the request was [sent], or before. */
internal open class SimeeUnavailableException(
  message: String,
  cause: Throwable? = null,
  val sent: Boolean = false,
) : RuntimeException(message, cause)

/** The thread was interrupted during a call (a test past its `timeout`), and still is. */
internal class SimeeInterruptedException(message: String, cause: Throwable? = null) :
  SimeeUnavailableException(message, cause)

/** A call ran past the time the caller gave it. */
internal class SimeeTimeoutException(message: String) : RuntimeException(message)

/** simee's API: one method call, blocking until its result. */
internal fun interface SimeeApi {
  fun call(method: String, params: JsonObject, timeoutMs: Long): JsonElement
}

/**
 * simee's JSON-lines API over the Unix socket of `simee serve` (docs/api.md): a request line, a
 * response line. Each call has a connection of its own, so tests in parallel don't share one.
 */
internal class SimeeClient(val socketPath: String = SimeeSocketPath.resolve()) : SimeeApi {

  override fun call(method: String, params: JsonObject, timeoutMs: Long): JsonElement {
    val timedOut = AtomicBoolean(false)
    var sent = false
    try {
      SocketChannel.open(StandardProtocolFamily.UNIX).use { channel ->
        // A blocking channel has no read timeout: closing it from outside ends the read.
        val deadline =
          WATCHDOG.schedule(
            {
              timedOut.set(true)
              channel.close()
            },
            timeoutMs,
            TimeUnit.MILLISECONDS,
          )
        try {
          channel.connect(UnixDomainSocketAddress.of(socketPath))
          val request = buildJsonObject {
            put("id", REQUEST_ID)
            put("method", method)
            put("params", params)
          }
          val bytes = ByteBuffer.wrap("$request\n".encodeToByteArray())
          while (bytes.hasRemaining()) channel.write(bytes)
          sent = true
          return parse(readLine(channel))
        } finally {
          deadline.cancel(false)
        }
      }
    } catch (e: IOException) {
      if (timedOut.get()) throw SimeeTimeoutException("`$method` didn't answer in $timeoutMs ms")
      if (e is ClosedByInterruptException) {
        throw SimeeInterruptedException("the thread was interrupted during `$method`", e)
      }
      throw SimeeUnavailableException(
        "no simee server answered at $socketPath: ${e.message ?: e} (start one with `simee serve`)",
        e,
        sent,
      )
    }
  }

  private fun readLine(channel: SocketChannel): String {
    val line = ByteArrayOutputStream()
    val buffer = ByteBuffer.allocate(READ_BYTES)
    while (true) {
      if (channel.read(buffer.clear()) < 0) throw IOException("the server closed the connection")
      buffer.flip()
      val bytes = ByteArray(buffer.remaining()).also { buffer.get(it) }
      val end = bytes.indexOf('\n'.code.toByte())
      line.write(bytes, 0, if (end < 0) bytes.size else end)
      if (end >= 0) return line.toByteArray().decodeToString()
    }
  }

  private fun parse(line: String): JsonElement {
    val reply =
      try {
        Json.parseToJsonElement(line) as? JsonObject
      } catch (e: SerializationException) {
        throw SimeeUnavailableException("the server at $socketPath doesn't speak simee's API", e)
      } ?: throw SimeeUnavailableException("the server at $socketPath doesn't speak simee's API")
    if (reply["ok"] == JsonPrimitive(true)) return reply["result"] ?: JsonNull
    val detail = reply["error_detail"] as? JsonObject
    throw SimeeApiException(
      (reply["error"] as? JsonPrimitive)?.content ?: "error",
      (detail?.get("retryable") as? JsonPrimitive)?.booleanOrNull,
      (detail?.get("retry_after_ms") as? JsonPrimitive)?.longOrNull,
    )
  }

  private companion object {
    private const val REQUEST_ID = 1
    private const val READ_BYTES = 1 shl 16
    private val WATCHDOG: ScheduledExecutorService =
      Executors.newSingleThreadScheduledExecutor { task ->
        Thread(task, "simee-client-timeout").apply { isDaemon = true }
      }
  }
}

/** Where the server listens, by the rule `simee serve` picks it. */
internal object SimeeSocketPath {
  private const val MAC_MAX_BYTES = 103
  private const val LINUX_MAX_BYTES = 107
  private const val FNV_OFFSET = -0x340d631b7bdddcdbL
  private const val FNV_PRIME = 0x100000001b3L

  fun resolve(
    env: (String) -> String? = System::getenv,
    linux: Boolean = System.getProperty("os.name").orEmpty().startsWith("Linux"),
  ): String {
    env("SIMEE_SOCKET")
      ?.takeIf { it.isNotEmpty() }
      ?.let {
        return it
      }
    val state = env("SIMEE_STATE_DIR")?.takeIf { it.startsWith("/") }
    if (state != null) {
      val path = "${state.trimEnd('/')}/simee.sock"
      val limit = if (linux) LINUX_MAX_BYTES else MAC_MAX_BYTES
      if (path.encodeToByteArray().size <= limit) return path
      // Too long for a Unix socket: the server listens at the FNV-1a hash of the directory.
      var hash = FNV_OFFSET
      for (byte in state.encodeToByteArray()) {
        hash = (hash xor (byte.toLong() and 0xff)) * FNV_PRIME
      }
      return "/tmp/simee-${java.lang.Long.toHexString(hash).padStart(8, '0')}.sock"
    }
    val tmp = env("TMPDIR")?.takeIf { it.isNotEmpty() } ?: "/tmp"
    return "${tmp.trimEnd('/')}/simee.sock"
  }
}
