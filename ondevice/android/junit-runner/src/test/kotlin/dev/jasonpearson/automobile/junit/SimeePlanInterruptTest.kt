package dev.jasonpearson.automobile.junit

import java.net.StandardProtocolFamily
import java.net.UnixDomainSocketAddress
import java.nio.ByteBuffer
import java.nio.channels.AsynchronousCloseException
import java.nio.channels.Channels
import java.nio.channels.ServerSocketChannel
import java.nio.channels.SocketChannel
import java.nio.file.Files
import java.nio.file.Path
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import kotlin.concurrent.thread
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

/**
 * #5125: JUnit interrupts a test past its `timeout`. The plan it was in is canceled and its session
 * closed, over real connections: an interrupted thread's own would close as they open.
 */
class SimeePlanInterruptTest {
  private lateinit var dir: Path
  private lateinit var server: ServerSocketChannel
  private val methods = CopyOnWriteArrayList<String>()
  private val running = CountDownLatch(1)
  private val canceled = CountDownLatch(1)

  @Before
  fun listen() {
    dir = Files.createTempDirectory("si")
    server = ServerSocketChannel.open(StandardProtocolFamily.UNIX)
    server.bind(UnixDomainSocketAddress.of(dir.resolve("s")))
    thread(isDaemon = true) {
      try {
        while (true) server.accept().let { peer -> thread(isDaemon = true) { peer.use(::serve) } }
      } catch (_: AsynchronousCloseException) {
        // The test is over.
      }
    }
  }

  @After
  fun stop() {
    server.close()
    dir.toFile().deleteRecursively()
  }

  private fun serve(peer: SocketChannel) {
    val line = Channels.newInputStream(peer).bufferedReader().readLine()
    val method = Json.parseToJsonElement(line).jsonObject.getValue("method").jsonPrimitive.content
    methods += method
    val result =
      when (method) {
        "session_open" -> """{"session": "s1", "device": "pixel", "owner": "session:s1"}"""
        "plan_run" -> {
          // It runs until it is canceled, whoever is still there to hear of it.
          running.countDown()
          canceled.await(WAIT_S, TimeUnit.SECONDS)
          return
        }
        "plan_cancel" -> "{}".also { canceled.countDown() }
        "plan_status" -> """{"status": "canceled"}"""
        else -> "{}"
      }
    peer.write(ByteBuffer.wrap("{\"id\":1,\"ok\":true,\"result\":$result}\n".toByteArray()))
  }

  @Test
  fun `an interrupted test cancels its plan and closes its session`() {
    var result: AutoMobilePlanExecutionResult? = null
    var stillInterrupted = false
    val backend = SimeePlanBackend(SimeeClient(dir.resolve("s").toString()), env = { null })
    val test = thread {
      val plan = PlanSource("name: p\nsteps:\n  - tool: observe\n", null)
      result = backend.execute(plan, emptyMap(), AutoMobilePlanExecutionOptions(maxRetries = 2))
      stillInterrupted = Thread.currentThread().isInterrupted
    }
    assertTrue("the plan didn't start: $methods", running.await(WAIT_S, TimeUnit.SECONDS))
    test.interrupt()
    test.join(TimeUnit.SECONDS.toMillis(WAIT_S))
    assertFalse("it still runs: $methods", test.isAlive)
    assertEquals(
      listOf("session_open", "plan_run", "plan_cancel", "plan_status", "session_close"),
      methods.toList(),
    )
    val error = checkNotNull(result).errorMessage
    assertTrue(error, "interrupted" in error && "canceled" in error)
    assertTrue("the interrupt is the caller's to see", stillInterrupted)
  }

  private companion object {
    private const val WAIT_S = 30L
  }
}
