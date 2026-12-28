package dev.jasonpearson.automobile.junit

import java.util.concurrent.Executors
import java.util.concurrent.ScheduledExecutorService
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put

/**
 * Tells simee every [everyMs] that [session]'s test is alive, until it is closed (simee#5119). simee
 * releases the session, and resets its device, about 10 s after the last heartbeat; a `plan_run` in
 * flight keeps it from being idle, however long the plan is.
 */
internal class SimeeSessionHeartbeat(
  private val api: SimeeApi,
  private val session: String,
  everyMs: Long = EVERY_MS,
) : AutoCloseable {
  @Volatile private var ended = false
  private val beats: ScheduledFuture<*> =
    BEATS.scheduleWithFixedDelay(::beat, everyMs, everyMs, TimeUnit.MILLISECONDS)

  private fun beat() {
    if (ended) return
    try {
      api.call("session_heartbeat", buildJsonObject { put("session", session) }, CALL_MS)
    } catch (e: SimeeApiException) {
      // The plan's own call says what became of it.
      if (e.message.orEmpty().startsWith("session_ended:")) ended = true
    } catch (_: SimeeUnavailableException) {
      // A server starting again: the next one tries it.
    } catch (_: SimeeTimeoutException) {}
  }

  override fun close() {
    ended = true
    beats.cancel(false)
  }

  companion object {
    const val EVERY_MS = 2_000L
    private const val CALL_MS = 2_000L
    private val BEATS: ScheduledExecutorService =
      Executors.newSingleThreadScheduledExecutor { task ->
        Thread(task, "simee-session-heartbeat").apply { isDaemon = true }
      }
  }
}
