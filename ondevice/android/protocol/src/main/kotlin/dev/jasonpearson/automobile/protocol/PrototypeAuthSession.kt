package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.longOrNull
import kotlinx.serialization.json.put

/**
 * The fake identity provider's rules (#4094): what a sign-in stores and answers, and what a stored
 * session is worth at launch. The Swift twin is `PrototypeAuthSession`; both replay
 * `test/fixtures/prototype-auth/`.
 *
 * The token lives only in [Session.stored], the text for the Keystore. Nothing else here carries
 * it, and [Session] never prints it.
 */
object PrototypeAuthSession {
  const val DEFAULT_TTL_SECONDS = 3600L

  /** Where `auth.signIn` writes, and `auth.signOut` removes from, without an `into`. */
  const val DEFAULT_INTO = "/data/session"

  const val CANCELLED = "cancelled"
  const val UNAVAILABLE = "unavailable"
  const val PLATFORM_ERROR = "platform_error"

  data class Account(val id: String, val name: String, val email: String)

  /** The root `auth` block of a validated spec. */
  data class Provider(val accounts: List<Account>, val ttlMs: Long) {
    fun account(id: String): Account? = accounts.firstOrNull { it.id == id }

    companion object {
      fun of(block: JsonObject): Provider =
        Provider(
          (block["accounts"] as? JsonArray).orEmpty().mapNotNull {
            val account = it as? JsonObject ?: return@mapNotNull null
            Account(
              account.text("id") ?: return@mapNotNull null,
              account.text("name").orEmpty(),
              account.text("email").orEmpty(),
            )
          },
          ((block["sessionTtlSeconds"] as? JsonPrimitive)?.longOrNull ?: DEFAULT_TTL_SECONDS) *
            1000L,
        )
    }
  }

  class Session(private val token: String, val userId: String, val expiresAtMs: Long) {
    /** The text the secure store keeps. It carries the token: never log or report it. */
    fun stored(): String = buildJsonObject {
      put("token", token)
      put("userId", userId)
      put("expiresAtMs", expiresAtMs)
    }
      .toString()

    override fun toString() = "Session(<redacted>)"
  }

  data class Failure(val code: String, val message: String)

  sealed interface SignIn {
    class Accepted(val session: Session, val account: Account) : SignIn {
      /** What the call answers and `into` receives. */
      val result: JsonObject = buildJsonObject {
        put("userId", account.id)
        put("name", account.name)
        put("email", account.email)
      }
    }

    data class Refused(val failure: Failure) : SignIn
  }

  /** A sign-in's result `{userId}`, from the chooser or the host, against the listed accounts. */
  fun signIn(result: JsonElement?, provider: Provider, tokenId: String, nowMs: Long): SignIn {
    val userId =
      (result as? JsonObject)?.text("userId")
        ?: return SignIn.Refused(
          Failure(PLATFORM_ERROR, "the sign-in result names no userId"),
        )
    val account =
      provider.account(userId)
        ?: return SignIn.Refused(Failure(PLATFORM_ERROR, "no account $userId"))
    return SignIn.Accepted(Session("fake-$tokenId", account.id, nowMs + provider.ttlMs), account)
  }

  /** `cancelled` and `unavailable` keep their code; any other is `platform_error`. */
  fun failure(code: String, message: String): Failure =
    Failure(if (code == CANCELLED || code == UNAVAILABLE) code else PLATFORM_ERROR, message)

  /** `/platform/auth`. */
  fun platformState(session: Session?): JsonObject = buildJsonObject {
    put("signedIn", session != null)
    session?.let { put("userId", it.userId) }
  }

  sealed interface Restored {
    data object None : Restored

    class Valid(val session: Session) : Restored

    /** Past its end: the entry goes, and the spec hears `auth.sessionExpired`. */
    data object Expired : Restored

    /** Unreadable, or for an account the spec no longer lists: the entry goes quietly. */
    data object Dropped : Restored
  }

  fun restore(stored: String?, provider: Provider, nowMs: Long): Restored {
    if (stored == null) return Restored.None
    val session = parse(stored) ?: return Restored.Dropped
    return when {
      session.expiresAtMs <= nowMs -> Restored.Expired
      provider.account(session.userId) == null -> Restored.Dropped
      else -> Restored.Valid(session)
    }
  }

  private fun parse(stored: String): Session? {
    // The parser's exception quotes its input, so it stops here.
    val fields = runCatching { Json.parseToJsonElement(stored).jsonObject }.getOrNull()
    val expiresAt = fields?.get("expiresAtMs") as? JsonPrimitive
    return Session(
      fields?.text("token") ?: return null,
      fields.text("userId") ?: return null,
      expiresAt?.takeIf { !it.isString }?.longOrNull ?: return null,
    )
  }

  private fun JsonObject.text(key: String): String? =
    (get(key) as? JsonPrimitive)?.takeIf { it.isString }?.contentOrNull
}
