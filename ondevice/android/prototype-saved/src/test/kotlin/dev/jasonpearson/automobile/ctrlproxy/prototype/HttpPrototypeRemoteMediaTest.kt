package dev.jasonpearson.automobile.ctrlproxy.prototype

import java.io.File
import kotlinx.coroutines.async
import kotlinx.coroutines.runBlocking
import okhttp3.Dns
import okhttp3.OkHttpClient
import okhttp3.Protocol
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody.Companion.toResponseBody
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder

/** Media from a URL (#4078), answered by an interceptor: no socket and no DNS. */
class HttpPrototypeRemoteMediaTest {
  @get:Rule val folder = TemporaryFolder()
  private val asked = mutableListOf<String>()

  private fun media(maxFiles: Int = 8, reply: (Request) -> Response) =
    HttpPrototypeRemoteMedia(
      OkHttpClient.Builder()
        .dns(Dns { error("No DNS expected") })
        .addInterceptor {
          asked += it.request().url.toString()
          reply(it.request())
        }
        .build(),
      directory(),
      maxFileBytes = 10,
      maxFiles = maxFiles,
    )

  private fun directory() = File(folder.root, "media")

  private fun response(
    request: Request,
    bytes: ByteArray = byteArrayOf(1, 2, 3),
    code: Int = 200,
    location: String? = null,
  ) =
    Response.Builder()
      .request(request)
      .protocol(Protocol.HTTP_1_1)
      .code(code)
      .message("scripted")
      .body(bytes.toResponseBody())
      .apply { location?.let { header("Location", it) } }
      .build()

  private suspend fun refusal(media: PrototypeRemoteMedia, url: String): Pair<String, String> =
    try {
      media.fetch(url)
      error("Expected a refusal")
    } catch (error: PrototypeRemoteMediaException) {
      error.code to error.note
    }

  @Test
  fun `a file is downloaded once, also for two players at a time, and named by no URL`() =
    runBlocking {
      File(directory().apply { mkdirs() }, "left").writeBytes(byteArrayOf(9))
      val media = media { response(it) }
      val url = "https://clips.example/secret.mp4"
      val both = List(2) { async { media.fetch(url) } }.map { it.await() }
      assertEquals(both[0], both[1])
      assertArrayEquals(byteArrayOf(1, 2, 3), both[0].readBytes())
      assertEquals(listOf(url), asked)
      // An earlier process's file and the partial one are gone.
      assertEquals(listOf(both[0].name), directory().list()?.toList())
      assertFalse("secret" in both[0].name)
    }

  @Test
  fun `the file used longest ago goes first`() = runBlocking {
    val media = media(maxFiles = 2) { response(it) }
    val (a, b) = listOf("a", "b").map { media.fetch("https://clips.example/$it") }
    media.fetch("https://clips.example/a")
    media.fetch("https://clips.example/c")
    assertTrue(a.isFile)
    assertFalse(b.isFile)
    assertEquals(3, asked.size)
  }

  @Test
  fun `what isn't https on a public address is refused, a redirect to one too`() = runBlocking {
    val media = media { response(it, code = 302, location = "https://169.254.169.254/x") }
    for (url in listOf("http://clips.example/a", "https://user@clips.example/a", "https://10.0.0.1/a")) {
      assertEquals(url, "blocked_egress", refusal(media, url).first)
    }
    assertTrue(asked.isEmpty())
    assertEquals("blocked_egress", refusal(media, "https://clips.example/a").first)
    assertEquals(1, asked.size)
  }

  @Test
  fun `a failed download says why without the URL and leaves nothing behind`() = runBlocking {
    val url = "https://clips.example/secret.mp4"
    val large = refusal(media { response(it, ByteArray(11)) }, url)
    assertEquals("network" to "the media can't be downloaded: it has more than 10 bytes", large)
    val missing = refusal(media { response(it, code = 404) }, url)
    assertEquals("network" to "the media can't be downloaded: the server answered 404", missing)
    val broken = refusal(media { throw java.io.IOException("no route to $url") }, url)
    assertEquals("network", broken.first)
    assertFalse("secret" in broken.second)
    assertTrue(directory().list().isNullOrEmpty())
  }
}
