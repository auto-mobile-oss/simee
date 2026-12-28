@file:OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)

package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.protocol.PrototypeResult
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.PipedInputStream
import java.io.PipedOutputStream
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

/** On Robolectric for the `Log` a failed close writes to. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [35], manifest = Config.NONE)
class AppAttachStreamsTest {
  private class Target : AttachTarget {
    override val appInstanceId = "test-instance"

    override suspend fun patch(id: String, baseRevision: Long?, ops: JsonArray) =
      PrototypeResult(0, success = true, revision = 2)

    override suspend fun status() = buildJsonObject { put("shown", false) }
  }

  private fun TestScope.agent(token: String?) =
    AppAttachAgent(token, Target(), backgroundScope, clock = { 0 }, log = {})

  private fun streams(input: String, output: ByteArrayOutputStream = ByteArrayOutputStream()) =
    AttachStreams("secret", ByteArrayInputStream(input.toByteArray()), output)

  private fun TestScope.entrance() = AttachEntrance(StandardTestDispatcher(testScheduler))

  @Test
  fun `given streams serve the agent and nothing listens`() = runBlocking {
    val toApp = PipedOutputStream()
    val fromApp = PipedInputStream(1 shl 16)
    val entrance = AttachEntrance()
    entrance.give(AttachStreams("secret", PipedInputStream(toApp), PipedOutputStream(fromApp)))
    val scope = CoroutineScope(coroutineContext + SupervisorJob())
    val token = entrance.token { error("the stamped token isn't read") }
    entrance.open(AppAttachAgent(token, Target(), scope, clock = { 0 }, log = {}), scope) {
      fail("a listener opened beside the streams")
    }
    val answers = fromApp.bufferedReader()
    suspend fun ask(line: String) =
      withContext(Dispatchers.IO) {
        toApp.write("$line\n".toByteArray())
        toApp.flush()
        attachJson.parseToJsonElement(answers.readLine()).jsonObject
      }

    assertEquals(
      JsonPrimitive("hello_result"),
      ask("""{"type":"hello","token":"secret"}""")["type"],
    )
    val patched = ask("""{"type":"patch_prototype","requestId":"1","id":"home","ops":[]}""")
    assertEquals(JsonPrimitive("1"), patched["requestId"])
    assertEquals(JsonPrimitive(true), patched["success"])
    assertEquals(JsonPrimitive(2), patched["revision"])
    toApp.close()
    scope.cancel()
  }

  @Test
  fun `both streams close though closing one fails`() = runTest {
    var closed = false
    val input =
      object : java.io.InputStream() {
        override fun read() = -1

        override fun close() = throw IOException("fake close failure")
      }
    val output =
      object : ByteArrayOutputStream() {
        override fun close() {
          closed = true
        }
      }
    val entrance = entrance()
    entrance.give(AttachStreams("secret", input, output))
    entrance.open(agent(entrance.token { null }), backgroundScope) { fail("listened") }
    runCurrent()
    assertTrue(closed)
  }

  @Test
  fun `a wrong token gets no answer`() = runTest {
    val output = ByteArrayOutputStream()
    val entrance = entrance()
    entrance.give(streams("""{"type":"hello","token":"guess"}""" + "\n", output))
    entrance.open(agent(entrance.token { null }), backgroundScope) { fail("listened") }
    runCurrent()
    assertEquals(0, output.size())
  }

  @Test
  fun `without streams the listener opens with the stamped token`() = runTest {
    val entrance = entrance()
    var listened = 0
    assertEquals("stamped", entrance.token { "stamped" })
    entrance.open(agent("stamped"), backgroundScope) { listened++ }
    runCurrent()
    assertEquals(1, listened)
  }

  @Test
  fun `streams come before the first activity, once, with a token`() {
    val entrance = AttachEntrance()
    entrance.give(streams(""))
    assertThrows(IllegalStateException::class.java) { entrance.give(streams("")) }

    val late = AttachEntrance()
    late.token { null }
    assertThrows(IllegalStateException::class.java) { late.give(streams("")) }

    assertThrows(IllegalArgumentException::class.java) {
      AttachStreams(" ", ByteArrayInputStream(ByteArray(0)), ByteArrayOutputStream())
    }
  }

  @Test
  fun `a line over the limit ends the connection`() {
    fun connection(input: java.io.InputStream) =
      StreamConnection(input, ByteArrayOutputStream(), {}, Dispatchers.Unconfined)
    runBlocking {
      assertThrows(IOException::class.java) {
        runBlocking { connection(ByteArrayInputStream("12345\n".toByteArray())).readLine(4) }
      }
      assertEquals("1234", connection(ByteArrayInputStream("1234\r\n".toByteArray())).readLine(5))
      val endless =
        object : java.io.InputStream() {
          override fun read() = 'a'.code
        }
      assertThrows(IOException::class.java) { runBlocking { connection(endless).readLine() } }
    }
  }
}
