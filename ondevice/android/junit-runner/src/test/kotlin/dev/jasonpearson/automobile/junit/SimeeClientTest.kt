package dev.jasonpearson.automobile.junit

import java.net.StandardProtocolFamily
import java.net.UnixDomainSocketAddress
import java.nio.ByteBuffer
import java.nio.channels.Channels
import java.nio.channels.ServerSocketChannel
import java.nio.channels.SocketChannel
import java.nio.file.Files
import java.nio.file.Path
import kotlin.concurrent.thread
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test

class SimeeClientTest {
  private lateinit var dir: Path
  private lateinit var server: ServerSocketChannel
  private val socket
    get() = dir.resolve("s").toString()

  @Before
  fun listen() {
    dir = Files.createTempDirectory("sc")
    server = ServerSocketChannel.open(StandardProtocolFamily.UNIX)
    server.bind(UnixDomainSocketAddress.of(socket))
  }

  @After
  fun stop() {
    server.close()
    dir.toFile().deleteRecursively()
  }

  /** Serves one connection: reads its request line, then writes [chunks] and closes. */
  private fun answer(vararg chunks: String): () -> String {
    var request = ""
    val served = thread {
      server.accept().use { peer: SocketChannel ->
        request = Channels.newInputStream(peer).bufferedReader().readLine()
        for (chunk in chunks) peer.write(ByteBuffer.wrap(chunk.toByteArray()))
      }
    }
    return {
      served.join()
      request
    }
  }

  @Test
  fun `a call is a request line and its reply's result`() {
    val request = answer("""{"id":1,"ok":true,"res""", """ult":{"a":"\u00e9"}}""", "\n")
    val result = SimeeClient(socket).call("devices", JsonObject(emptyMap()), 10_000)
    assertEquals(Json.parseToJsonElement("""{"a":"\u00e9"}"""), result)
    val want = Json.parseToJsonElement("""{"id":1,"method":"devices","params":{}}""")
    assertEquals(want, Json.parseToJsonElement(request()))
  }

  @Test
  fun `the server's error, a dropped connection and a stranger are told apart`() {
    answer("{\"id\":1,\"ok\":false,\"error\":\"host_hold: busy\"}\n")
    val call = { SimeeClient(socket).call("boot", JsonObject(emptyMap()), 10_000) }
    assertEquals("host_hold: busy", assertThrows(SimeeApiException::class.java) { call() }.message)
    answer("{\"id\":1")
    assertThrows(SimeeUnavailableException::class.java) { call() }
    answer("HTTP/1.1 400\n")
    assertThrows(SimeeUnavailableException::class.java) { call() }
  }

  @Test
  fun `an error keeps what its detail says about trying again`() {
    fun failed(detail: String): Pair<Boolean?, Long?> {
      answer("""{"id":1,"ok":false,"error":"x: y"$detail}""", "\n")
      val e =
        assertThrows(SimeeApiException::class.java) {
          SimeeClient(socket).call("session_open", JsonObject(emptyMap()), 10_000)
        }
      assertEquals("x: y", e.message)
      return e.retryable to e.retryAfterMs
    }
    assertEquals(
      true to 2_000L,
      failed(""","error_detail":{"code":"x","retryable":true,"retry_after_ms":2000}"""),
    )
    assertEquals(
      false to null,
      failed(""","error_detail":{"code":"x","retryable":false,"retry_after_ms":null}"""),
    )
    assertEquals(null to null, failed(""))
  }

  @Test
  fun `a server that never answers is a timeout`() {
    val e =
      assertThrows(SimeeTimeoutException::class.java) {
        SimeeClient(socket).call("plan_run", JsonObject(emptyMap()), 200)
      }
    assertTrue(e.message.orEmpty(), "plan_run" in e.message.orEmpty())
  }

  @Test
  fun `the socket is where simee serve listens`() {
    fun path(vararg env: Pair<String, String>) = SimeeSocketPath.resolve(env.toMap()::get, linux = false)
    assertEquals("/x/a.sock", path("SIMEE_SOCKET" to "/x/a.sock", "SIMEE_STATE_DIR" to "/s"))
    assertEquals("/s/simee.sock", path("SIMEE_STATE_DIR" to "/s", "TMPDIR" to "/t/"))
    assertEquals("/t/simee.sock", path("TMPDIR" to "/t/"))
    assertEquals("/tmp/simee.sock", path())
    // A directory too long for a socket: the hash is what the Python client computes.
    assertEquals("/tmp/simee-79cc3099d4ac92fe.sock", path("SIMEE_STATE_DIR" to "/" + "d".repeat(120)))
  }
}
