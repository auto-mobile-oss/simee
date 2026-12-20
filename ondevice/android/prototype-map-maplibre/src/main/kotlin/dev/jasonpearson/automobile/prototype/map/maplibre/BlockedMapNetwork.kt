package dev.jasonpearson.automobile.prototype.map.maplibre

import java.io.IOException
import okhttp3.Call
import okhttp3.Interceptor
import okhttp3.OkHttpClient

/**
 * The HTTP client MapLibre is handed instead of its own: every request fails before a connection
 * is opened. The plain style asks for nothing, so this never fires on a correct build; it is the
 * second lock, so a style, a sprite or a tile that did name a URL would fail where it can be seen
 * rather than reach the network (#4098).
 */
internal object BlockedMapNetwork {
  /** How many requests were refused, for tests and for `inspect`. */
  @Volatile var refused = 0
    private set

  val refusal: Interceptor = Interceptor { chain ->
    refused++
    throw IOException("The prototype map makes no network requests: ${chain.request().url.host}")
  }

  val factory: Call.Factory = OkHttpClient.Builder().addInterceptor(refusal).build()
}
