package dev.jasonpearson.automobile.prototype.appshell

import android.content.Context
import android.util.Log
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeAuthModule
import dev.jasonpearson.automobile.protocol.PrototypeAuthSession
import dev.jasonpearson.automobile.protocol.PrototypeOAuth
import dev.jasonpearson.automobile.protocol.PrototypeRequestError
import dev.jasonpearson.automobile.protocol.PrototypeRequestErrorCode
import dev.jasonpearson.automobile.protocol.PrototypeRequestResponse
import dev.jasonpearson.automobile.prototype.PrototypeHttpClient
import dev.jasonpearson.automobile.prototype.PrototypeHttpRequest
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.io.InputStream
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.SocketTimeoutException
import java.net.URI
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonPrimitive

/** The most of an answer that is read, as for a request the host makes. */
internal const val MAX_RESPONSE_BYTES = 256 * 1024
private const val TOKEN_TIMEOUT_MS = 10_000

private class TooLarge : IOException("the answer is larger than $MAX_RESPONSE_BYTES bytes")

internal class Answer(val status: Int, val headers: Map<String, String>, val body: String)

/**
 * One request over the platform's own HTTP stack. It follows no redirect, so what is in [headers]
 * reaches [url]'s origin and no other; loopback goes past any proxy.
 */
private fun send(
  url: String,
  method: String,
  headers: Map<String, String>,
  body: ByteArray?,
  timeoutMs: Int,
): Answer {
  val target = URI(url).toURL()
  val connection =
    (if (PrototypeOAuth.isLoopback(url)) target.openConnection(Proxy.NO_PROXY)
    else target.openConnection())
      as HttpURLConnection
  try {
    connection.instanceFollowRedirects = false
    connection.useCaches = false
    connection.connectTimeout = timeoutMs
    connection.readTimeout = timeoutMs
    connection.requestMethod = method
    headers.forEach { (name, value) -> connection.setRequestProperty(name, value) }
    if (body != null) {
      connection.doOutput = true
      connection.outputStream.use { it.write(body) }
    }
    val status = connection.responseCode
    val stream = if (status < 400) connection.inputStream else connection.errorStream
    val text = stream?.use(::readBounded).orEmpty()
    val received =
      connection.headerFields.entries
        .mapNotNull { (name, values) -> name?.lowercase()?.let { it to values.joinToString(", ") } }
        .filter { it.first != "set-cookie" }
        .toMap()
    return Answer(status, received, text)
  } finally {
    connection.disconnect()
  }
}

private fun readBounded(input: InputStream): String {
  val read = ByteArrayOutputStream()
  val buffer = ByteArray(8192)
  while (true) {
    val count = input.read(buffer)
    if (count < 0) break
    if (read.size() + count > MAX_RESPONSE_BYTES) throw TooLarge()
    read.write(buffer, 0, count)
  }
  return read.toString("UTF-8")
}

/** The token request: the status and the body, which only [PrototypeOAuth.token] reads. */
internal fun postToken(config: PrototypeOAuth.Config, form: String): Pair<Int, String> {
  val answer =
    send(
      config.tokenEndpoint,
      "POST",
      mapOf(
        "Content-Type" to "application/x-www-form-urlencoded",
        "Accept" to "application/json",
      ),
      form.toByteArray(Charsets.UTF_8),
      TOKEN_TIMEOUT_MS,
    )
  return answer.status to answer.body
}

/** The stored session's token for [config], read when a request is sent and held nowhere else. */
@OptIn(InternalAutoMobilePrototypeApi::class)
internal fun appShellBearer(context: Context, config: PrototypeOAuth.Config): (String) -> String? {
  val store = PrototypeAuthModule.store(context.applicationContext)
  return { prototypeId ->
    try {
      store
        .load(prototypeId)
        ?.let(PrototypeAuthSession::parse)
        ?.bearer(config, System.currentTimeMillis())
    } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
      Log.w("PrototypeAppShell", "Cannot read the session (${error.javaClass.simpleName})")
      null
    }
  }
}

/**
 * The only transport of a stamped app that signs in for real (#4094). A request to an origin the
 * spec's `tokenAudience` doesn't list is refused; one to a listed origin carries the session's
 * token in `Authorization`, and an answer that sends the token back has it removed.
 */
@OptIn(InternalAutoMobilePrototypeApi::class)
internal class AppShellOAuthHttpClient(
  private val config: PrototypeOAuth.Config,
  private val bearer: (String) -> String?,
  private val io: CoroutineDispatcher = Dispatchers.IO,
) : PrototypeHttpClient {
  /** One resolved request of the prototype's. */
  data class Call(
    val prototypeId: String,
    val method: String,
    val url: String,
    val headers: Map<String, String>,
    val body: JsonElement? = null,
    val timeoutMs: Int = 10_000,
  )

  override suspend fun execute(request: PrototypeHttpRequest): PrototypeRequestResponse {
    if (request.uploadBody != null)
      return failed(PrototypeRequestErrorCode.INVALID_REQUEST, "This app can't upload files")
    return send(
      Call(
        request.prototypeId,
        request.method,
        request.url,
        request.headers,
        request.body,
        request.timeoutMs,
      ),
    )
  }

  suspend fun send(request: Call): PrototypeRequestResponse {
    if (!config.allows(request.url))
      return failed(
        PrototypeRequestErrorCode.BLOCKED_DESTINATION,
        "This app makes requests only to the origins in auth.tokenAudience",
      )
    return withContext(io) { perform(request) }
  }

  private fun perform(request: Call): PrototypeRequestResponse {
    val started = System.nanoTime()
    val token = bearer(request.prototypeId)
    val headers = request.headers.toMutableMap()
    if (token != null) {
      headers.keys.removeAll { it.equals("Authorization", ignoreCase = true) }
      headers["Authorization"] = "Bearer $token"
    }
    val body =
      request.body?.let {
        if (headers.keys.none { name -> name.equals("Content-Type", ignoreCase = true) })
          headers["Content-Type"] = "application/json"
        it.toString().toByteArray(Charsets.UTF_8)
      }
    val answer =
      try {
        send(request.url, request.method, headers, body, request.timeoutMs)
      } catch (_: TooLarge) {
        return failed(PrototypeRequestErrorCode.TOO_LARGE, "The response is too large")
      } catch (_: SocketTimeoutException) {
        return failed(PrototypeRequestErrorCode.TIMEOUT, "The request timed out")
      } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
        // Only the type: a message may quote a header.
        return failed(
          PrototypeRequestErrorCode.NETWORK,
          "Request failed (${error.javaClass.simpleName})",
        )
      }
    val parsed =
      if (answer.body.isEmpty()) null
      else
        answer
          .takeIf { it.headers["content-type"]?.contains("json") == true }
          ?.let { runCatching { Json.parseToJsonElement(it.body) }.getOrNull() }
          ?: JsonPrimitive(answer.body)
    val durationMs = (System.nanoTime() - started) / 1_000_000
    return PrototypeRequestResponse.Received(
      answer.status,
      if (token == null) answer.headers
      else answer.headers.mapValues { PrototypeOAuth.scrub(it.value, token) },
      if (token == null || parsed == null) parsed else PrototypeOAuth.scrub(parsed, token),
      durationMs,
    )
  }

  private fun failed(code: PrototypeRequestErrorCode, message: String) =
    PrototypeRequestResponse.Failed(PrototypeRequestError(code, message))
}
