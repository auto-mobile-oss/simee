package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeOAuthResult
import dev.jasonpearson.automobile.protocol.PrototypeAuthSession
import dev.jasonpearson.automobile.protocol.PrototypeOAuth
import dev.jasonpearson.automobile.protocol.PrototypeRequestErrorCode
import dev.jasonpearson.automobile.protocol.PrototypeRequestResponse
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import java.io.BufferedInputStream
import java.net.InetAddress
import java.net.ServerSocket
import java.net.URI
import java.net.URLDecoder
import java.util.concurrent.CopyOnWriteArrayList
import kotlin.concurrent.thread
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.UnconfinedTestDispatcher
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.shadows.ShadowLog

/**
 * One OAuth round trip (#4094) over real sockets: an authorization URL, the redirect, the code for
 * a token with its PKCE verifier, and a request that carries the token to the declared origin only.
 */
@OptIn(InternalAutoMobilePrototypeApi::class, ExperimentalCoroutinesApi::class)
@RunWith(RobolectricTestRunner::class)
class AppShellOAuthTest {
  private class Seen(val target: String, val headers: Map<String, String>, val body: String)

  /** An authorization server's token endpoint and an API, on loopback. */
  private class Server : AutoCloseable {
    private val socket = ServerSocket(0, 8, InetAddress.getByName("127.0.0.1"))
    val origin = "http://127.0.0.1:${socket.localPort}"
    val seen = CopyOnWriteArrayList<Seen>()
    var challenge = ""

    init {
      thread(isDaemon = true) { while (!socket.isClosed) runCatching { serve() } }
    }

    private fun serve() {
      socket.accept().use { client ->
        val input = BufferedInputStream(client.getInputStream())
        fun line() = buildString {
          while (true) {
            val byte = input.read()
            if (byte < 0 || byte == '\n'.code) break
            if (byte != '\r'.code) append(byte.toChar())
          }
        }
        val target = line().split(' ')[1]
        val headers = generateSequence {
          line().takeIf { it.isNotEmpty() }
        }
          .associate { it.substringBefore(':').lowercase() to it.substringAfter(':').trim() }
        val length = headers["content-length"]?.toInt() ?: 0
        val body =
          String(
            ByteArray(length).also {
              var at = 0
              while (at < length) at += input.read(it, at, length - at)
            },
          )
        seen += Seen(target, headers, body)
        val (status, answer) = answer(target, headers, body)
        val bytes = answer.toByteArray()
        client.getOutputStream().apply {
          write(
            ("HTTP/1.1 $status\r\nContent-Type: application/json\r\nConnection: close\r\n" +
                (if (target == "/away") "Location: http://127.0.0.1:1/x\r\n" else "") +
                "Content-Length: ${bytes.size}\r\n\r\n")
              .toByteArray(),
          )
          write(bytes)
          flush()
        }
      }
    }

    private fun answer(
      target: String,
      headers: Map<String, String>,
      body: String,
    ): Pair<String, String> {
      if (target == "/away") return "302 Found" to "{}"
      if (target == "/token") {
        val form =
          body.split('&').associate {
            it.substringBefore('=') to URLDecoder.decode(it.substringAfter('='), "UTF-8")
          }
        val proven =
          form["code"] == "the-code" &&
            PrototypeOAuth.challenge(form["code_verifier"].orEmpty()) == challenge
        return if (proven)
          "200 OK" to """{"access_token":"$SECRET","token_type":"Bearer","expires_in":600}"""
        else "400 Bad Request" to """{"error":"invalid_grant"}"""
      }
      return "200 OK" to """{"sent":"${headers["authorization"].orEmpty()}"}"""
    }

    override fun close() = socket.close()
  }

  private val server = Server()
  private val redirectUri = "amp-news://oauth/callback"
  private val config =
    PrototypeOAuth.Config(
      "${server.origin}/authorize",
      "${server.origin}/token",
      "app",
      emptyList(),
      setOf(server.origin),
    )

  @After fun stop() = server.close()

  private fun query(url: String, name: String) =
    URI(url).rawQuery.split('&').first { it.startsWith("$name=") }.substringAfter('=')

  private fun TestScope.oauth(opened: MutableList<String>) =
    AppShellOAuth(
      redirectUri,
      browser = {
        opened += it
        server.challenge = query(it, "code_challenge")
        true
      },
      io = UnconfinedTestDispatcher(testScheduler),
    )

  private fun request(url: String, headers: Map<String, String> = emptyMap()) =
    AppShellOAuthHttpClient.Call("news", "GET", url, headers)

  @Test
  fun aRoundTripSendsTheTokenToTheDeclaredOriginAlone() = runTest {
    ShadowLog.clear()
    val opened = mutableListOf<String>()
    val oauth = oauth(opened)
    val signIn = async(UnconfinedTestDispatcher(testScheduler)) { oauth.signIn(config) }
    val state = query(opened.single(), "state")
    assertTrue(oauth.redirect("$redirectUri?code=forged&state=other"))
    oauth.covered()
    assertTrue(oauth.redirect("$redirectUri?code=the-code&state=$state"))
    oauth.returned()
    val token = (signIn.await() as PrototypeOAuthResult.SignedIn).token
    assertEquals(SECRET, token.accessToken)

    val session =
      checkNotNull(
        PrototypeAuthSession.signedIn(
          token,
          PrototypeAuthSession.Provider(emptyList(), 60_000, config),
          System.currentTimeMillis(),
        ),
      )
    val client =
      AppShellOAuthHttpClient(
        config,
        { session.bearer(config, System.currentTimeMillis()) },
        UnconfinedTestDispatcher(testScheduler),
      )
    val answer =
      client.send(request("${server.origin}/me", mapOf("authorization" to "Basic x")))
        as PrototypeRequestResponse.Received
    assertEquals("Bearer $SECRET", server.seen.last().headers["authorization"])
    // The token is in the header alone, and an answer that echoes it has it removed.
    assertFalse(server.seen.any { SECRET in it.target || SECRET in it.body })
    assertEquals("""{"sent":"Bearer <redacted>"}""", answer.body.toString())

    val sent = server.seen.size
    val refused =
      client.send(request(server.origin.replace("127.0.0.1", "localhost") + "/me"))
        as PrototypeRequestResponse.Failed
    assertEquals(PrototypeRequestErrorCode.BLOCKED_DESTINATION, refused.error.code)
    assertEquals(sent, server.seen.size)
    val redirected = client.send(request("${server.origin}/away"))
    assertEquals(302, (redirected as PrototypeRequestResponse.Received).status)
    assertEquals(sent + 1, server.seen.size)

    assertFalse(ShadowLog.getLogs().any { SECRET in it.msg.orEmpty() })
    assertFalse(
      listOf(token.toString(), session.toString(), answer.toString()).any { SECRET in it },
    )
  }

  @Test
  fun closingTheBrowserCancels() = runTest {
    val oauth = oauth(mutableListOf())
    val signIn = async(UnconfinedTestDispatcher(testScheduler)) { oauth.signIn(config) }
    oauth.returned()
    assertFalse(signIn.isCompleted)
    oauth.covered()
    oauth.returned()
    assertEquals(
      PlatformErrorCode.CANCELLED,
      (signIn.await() as PrototypeOAuthResult.Failed).code,
    )
    assertTrue(server.seen.isEmpty())
  }

  @Test
  fun aRefusedCodeIsAnErrorThatQuotesNothing() = runTest {
    val opened = mutableListOf<String>()
    val oauth = oauth(opened)
    val signIn = async(UnconfinedTestDispatcher(testScheduler)) { oauth.signIn(config) }
    oauth.redirect("$redirectUri?code=wrong&state=${query(opened.single(), "state")}")
    val failed = signIn.await() as PrototypeOAuthResult.Failed
    assertEquals("The token endpoint gave no bearer token (HTTP 400)", failed.message)
    assertNull(failed.message.takeIf { "wrong" in it })
  }

  private companion object {
    const val SECRET = "s3cr3t-access-token"
  }
}
