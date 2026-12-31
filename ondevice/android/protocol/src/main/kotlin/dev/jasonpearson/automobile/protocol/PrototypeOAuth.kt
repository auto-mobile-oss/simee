package dev.jasonpearson.automobile.protocol

import java.net.URI
import java.net.URLDecoder
import java.net.URLEncoder
import java.security.MessageDigest
import java.util.Base64
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.longOrNull

/**
 * OAuth 2.0 authorization code with PKCE (RFC 6749, RFC 7636) for a public client, as far as it can
 * be data (#4094): the URLs, the token request and answer, and where a token may go. A stamped app
 * does the browsing and the network (`prototype-app-shell`); nothing else links a transport.
 *
 * No message made here quotes an answer, a code or a token.
 */
object PrototypeOAuth {
  const val CAPABILITY = "prototype_platform_auth_oauth_v1"
  private const val REDIRECT_SUFFIX = "://oauth/callback"
  private val LOOPBACK = setOf("127.0.0.1", "localhost")
  // RFC 6750's b64token: what an Authorization header can carry, and nothing that ends the line.
  private val BEARER = Regex("[A-Za-z0-9._~+/-]{1,8192}=*")

  fun isOAuth(auth: JsonElement?): Boolean =
    ((auth as? JsonObject)?.get("provider") as? JsonPrimitive)?.contentOrNull == "oauth"

  data class Config(
    val authorizationEndpoint: String,
    val tokenEndpoint: String,
    val clientId: String,
    val scopes: List<String>,
    /** The only origins the token goes to, normalized by [origin]. */
    val audience: Set<String>,
  ) {
    /** What a stored session is tied to: a spec that names other servers starts signed out. */
    val fingerprint: String
      get() =
        base64Url(
          sha256(
            (listOf(authorizationEndpoint, tokenEndpoint, clientId) + audience.sorted())
              .joinToString("\n"),
          ),
        )

    fun allows(url: String): Boolean = origin(url)?.let { it in audience } == true

    companion object {
      /** The block of a validated spec, or null when it isn't an `oauth` one that can be used. */
      fun of(block: JsonObject): Config? {
        if (!isOAuth(block)) return null
        val authorization = block.text("authorizationEndpoint") ?: return null
        val token = block.text("tokenEndpoint") ?: return null
        val audience =
          (block["tokenAudience"] as? JsonArray).orEmpty().mapNotNull {
            origin((it as? JsonPrimitive)?.contentOrNull.orEmpty())
          }
        if (origin(authorization) == null || origin(token) == null || audience.isEmpty())
          return null
        return Config(
          authorization,
          token,
          block.text("clientId") ?: return null,
          (block["scopes"] as? JsonArray).orEmpty().mapNotNull {
            (it as? JsonPrimitive)?.contentOrNull
          },
          audience.toSet(),
        )
      }
    }
  }

  /**
   * `scheme://host[:port]` of an absolute URL a token or a code may travel over: `https`, or `http`
   * to this device itself. Anything else, a URL with credentials included, is null.
   */
  fun origin(url: String): String? {
    val uri = runCatching { URI(url) }.getOrNull() ?: return null
    val scheme = uri.scheme?.lowercase() ?: return null
    val host = uri.host?.lowercase() ?: return null
    if (uri.rawUserInfo != null) return null
    if (scheme != "https" && !(scheme == "http" && host in LOOPBACK)) return null
    val standard = if (scheme == "https") 443 else 80
    val port = uri.port.takeIf { it != -1 && it != standard }
    return "$scheme://$host" + port?.let { ":$it" }.orEmpty()
  }

  fun isLoopback(url: String): Boolean =
    runCatching { URI(url).host?.lowercase() }.getOrNull() in LOOPBACK

  /** Where the authorization server sends the browser back: the app's own link scheme. */
  fun redirectUri(linkScheme: String) = linkScheme + REDIRECT_SUFFIX

  fun isRedirect(url: String, redirectUri: String) =
    url == redirectUri || url.startsWith("$redirectUri?") || url.startsWith("$redirectUri#")

  /** RFC 7636's `S256` challenge. */
  fun challenge(verifier: String): String = base64Url(sha256(verifier))

  /** 32 random bytes as a verifier or a `state`. */
  fun base64Url(bytes: ByteArray): String =
    Base64.getUrlEncoder().withoutPadding().encodeToString(bytes)

  fun authorizationUrl(
    config: Config,
    redirectUri: String,
    state: String,
    verifier: String,
  ): String =
    config.authorizationEndpoint +
      "?" +
      form(
        listOfNotNull(
          "response_type" to "code",
          "client_id" to config.clientId,
          "redirect_uri" to redirectUri,
          config.scopes.takeIf { it.isNotEmpty() }?.let { "scope" to it.joinToString(" ") },
          "state" to state,
          "code_challenge" to challenge(verifier),
          "code_challenge_method" to "S256",
        ),
      )

  fun tokenRequest(config: Config, redirectUri: String, code: String, verifier: String): String =
    form(
      listOf(
        "grant_type" to "authorization_code",
        "code" to code,
        "redirect_uri" to redirectUri,
        "client_id" to config.clientId,
        "code_verifier" to verifier,
      ),
    )

  sealed interface Redirect {
    /** The code is good for one token request with this sign-in's verifier. */
    class Code(val code: String) : Redirect {
      override fun toString() = "Code(<redacted>)"
    }

    /** The user said no at the server. */
    data object Denied : Redirect

    /** Another sign-in's or a forged one: it is ignored and the wait goes on. */
    data object Unrelated : Redirect

    data class Refused(val message: String) : Redirect
  }

  fun redirect(url: String, redirectUri: String, state: String): Redirect {
    if (!isRedirect(url, redirectUri)) return Redirect.Unrelated
    val query = url.substringAfter('?', "").substringBefore('#')
    val params =
      query.split('&').mapNotNull {
        val name = decode(it.substringBefore('=')) ?: return@mapNotNull null
        name to (decode(it.substringAfter('=', "")) ?: return@mapNotNull null)
      }
    fun only(name: String) = params.filter { it.first == name }.singleOrNull()?.second
    if (only("state") != state) return Redirect.Unrelated
    only("error")?.let {
      return if (it == "access_denied") Redirect.Denied
      else Redirect.Refused("the authorization server refused the sign-in")
    }
    val code = only("code")?.takeIf { it.isNotEmpty() }
    return code?.let(Redirect::Code) ?: Redirect.Refused("the authorization server sent no code")
  }

  class Token(val accessToken: String, val expiresInSeconds: Long?) {
    override fun toString() = "Token(<redacted>)"
  }

  /** The token endpoint's answer, or null when it holds no usable bearer token. */
  fun token(status: Int, body: String): Token? {
    if (status != 200) return null
    // The parser's exception quotes its input, so it stops here.
    val fields = runCatching { Json.parseToJsonElement(body).jsonObject }.getOrNull() ?: return null
    if (!fields.text("token_type").equals("bearer", ignoreCase = true)) return null
    val token = fields.text("access_token")?.takeIf(BEARER::matches) ?: return null
    val expiresIn = (fields["expires_in"] as? JsonPrimitive)?.longOrNull
    return Token(token, expiresIn?.takeIf { it > 0 })
  }

  /** [body] with the token taken out, for a server that sends it back. */
  fun scrub(body: JsonElement, token: String): JsonElement =
    when (body) {
      is JsonObject ->
        JsonObject(body.entries.associate { (k, v) -> scrub(k, token) to scrub(v, token) })
      is JsonArray -> JsonArray(body.map { scrub(it, token) })
      is JsonPrimitive ->
        if (body.isString && token in body.content) JsonPrimitive(scrub(body.content, token))
        else body
    }

  fun scrub(text: String, token: String) = text.replace(token, "<redacted>")

  private fun form(params: List<Pair<String, String>>) =
    params.joinToString("&") { (name, value) -> "$name=${URLEncoder.encode(value, "UTF-8")}" }

  private fun decode(text: String) = runCatching { URLDecoder.decode(text, "UTF-8") }.getOrNull()

  private fun sha256(text: String) =
    MessageDigest.getInstance("SHA-256").digest(text.toByteArray(Charsets.UTF_8))

  private fun JsonObject.text(key: String): String? =
    (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull
}
