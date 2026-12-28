@file:OptIn(kotlinx.coroutines.ExperimentalCoroutinesApi::class)

package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.protocol.PrototypeResult
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.IOException
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import kotlinx.serialization.json.*
import org.junit.Assert.*
import org.junit.Test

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
  fun `given streams serve the agent and nothing listens`() = runTest {
    val output = ByteArrayOutputStream()
    val entrance = entrance()
    entrance.give(
      streams(
        """{"type":"hello","token":"secret"}
{"type":"patch_prototype","requestId":"1","id":"home","ops":[]}
""",
        output,
      ),
    )
    val agent = agent(entrance.token { fail("the stamped token isn't read"); null })
    entrance.open(agent, backgroundScope) { fail("a listener opened beside the streams") }
    runCurrent()

    val frames = output.toString().trim().lines().map { attachJson.parseToJsonElement(it).jsonObject }
    assertEquals(JsonPrimitive("hello_result"), frames.first()["type"])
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
      StreamConnection(input, ByteArrayOutputStream(), {}, kotlinx.coroutines.Dispatchers.Unconfined)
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
