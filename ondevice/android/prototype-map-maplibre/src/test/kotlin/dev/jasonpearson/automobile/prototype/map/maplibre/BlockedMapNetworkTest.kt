package dev.jasonpearson.automobile.prototype.map.maplibre

import java.io.IOException
import okhttp3.OkHttpClient
import okhttp3.Request
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Test

class BlockedMapNetworkTest {
  @Test
  fun `a request through the map's client fails before any connection is made`() {
    val before = BlockedMapNetwork.refused
    val call =
      BlockedMapNetwork.factory.newCall(
        Request.Builder().url("https://tiles.invalid/0/0/0.pbf").build(),
      )
    try {
      call.execute().close()
      fail("the request must not reach the network")
    } catch (error: IOException) {
      assertTrue(error.message.orEmpty().contains("no network requests"))
      assertTrue(error.message.orEmpty().contains("tiles.invalid"))
    }
    assertEquals(before + 1, BlockedMapNetwork.refused)
  }

  @Test
  fun `the refusal holds for http and https`() {
    val client = OkHttpClient.Builder().addInterceptor(BlockedMapNetwork.refusal).build()
    for (url in listOf("http://a.invalid/", "https://b.invalid/x?y=1")) {
      val request = Request.Builder().url(url).build()
      try {
        client.newCall(request).execute().close()
        fail("$url must be refused")
      } catch (_: IOException) {
        // Refused, as designed.
      }
    }
  }
}
