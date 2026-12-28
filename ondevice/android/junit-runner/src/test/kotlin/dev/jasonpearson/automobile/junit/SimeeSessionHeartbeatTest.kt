package dev.jasonpearson.automobile.junit

import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonNull
import kotlinx.serialization.json.JsonPrimitive
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SimeeSessionHeartbeatTest {
  private val sent = AtomicInteger()

  /** The heartbeats have stopped: one on its way arrives, and no more come. */
  private fun assertQuiet() {
    Thread.sleep(50)
    val before = sent.get()
    Thread.sleep(100)
    assertEquals(before, sent.get())
  }

  @Test
  fun `a session is heartbeated while its plan runs and no longer`() {
    val three = CountDownLatch(3)
    val api = SimeeApi { method, params, _ ->
      when (method) {
        "session_open" ->
          Json.parseToJsonElement("""{"session": "s1", "device": "pixel", "owner": "session:s1"}""")
        "session_heartbeat" -> {
          assertEquals(JsonPrimitive("s1"), params["session"])
          sent.incrementAndGet()
          three.countDown()
          JsonNull
        }
        "plan_run" -> {
          assertTrue("heartbeats come during the run", three.await(10, TimeUnit.SECONDS))
          Json.parseToJsonElement("""{"status": "passed", "steps": []}""")
        }
        else -> JsonNull
      }
    }
    val plan = PlanSource("name: p\nsteps:\n  - tool: observe\n", null)
    val result =
      SimeePlanBackend(api, env = { null }, heartbeatMs = 5)
        .execute(plan, emptyMap(), AutoMobilePlanExecutionOptions())
    assertTrue(result.errorMessage, result.success)
    assertQuiet()
  }

  @Test
  fun `a failed heartbeat is tried again until the session has ended`() {
    val over = CountDownLatch(1)
    val api = SimeeApi { _, _, _ ->
      if (sent.incrementAndGet() < 3) throw SimeeUnavailableException("restarting")
      over.countDown()
      throw SimeeApiException("session_ended: session `s1` was released (idle_timeout)")
    }
    SimeeSessionHeartbeat(api, "s1", everyMs = 5).use {
      assertTrue(over.await(10, TimeUnit.SECONDS))
      assertQuiet()
    }
    assertEquals(3, sent.get())
  }
}
