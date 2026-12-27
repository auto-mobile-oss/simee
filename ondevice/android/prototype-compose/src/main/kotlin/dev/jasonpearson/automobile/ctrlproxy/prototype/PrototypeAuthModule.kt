package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.content.Context
import android.util.Log
import dev.jasonpearson.automobile.protocol.PrototypeAuthSession
import dev.jasonpearson.automobile.protocol.PrototypeIdGenerator
import dev.jasonpearson.automobile.protocol.PrototypePlatformReport
import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.protocol.PrototypeStoredValues
import dev.jasonpearson.automobile.protocol.SystemPrototypeIdGenerator
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.receiveAsFlow
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/**
 * Each prototype's stored sign-in, one text per prototype id. The text carries the session's token,
 * so an implementation must never put it in an error.
 */
@InternalAutoMobilePrototypeApi
interface PrototypeAuthSessionStore {
  fun load(id: String): String?

  fun save(id: String, session: String)

  /** Whether there was a session to delete. */
  fun delete(id: String): Boolean
}

/**
 * The session in the Keystore-encrypted store that `storage.secure` uses, apart from its values.
 */
@InternalAutoMobilePrototypeApi
class SecurePrototypeAuthSessionStore(private val values: () -> PrototypeSecureValueStore) :
  PrototypeAuthSessionStore {
  override fun load(id: String): String? =
    (values().load(entry(id))?.values?.get(KEY) as? JsonPrimitive)?.contentOrNull

  override fun save(id: String, session: String) =
    values().save(entry(id), PrototypeStoredValues(1, mapOf(KEY to JsonPrimitive(session))))

  override fun delete(id: String): Boolean = values().delete(entry(id)) > 0

  private companion object {
    // `#` can't be in a state key, so no spec's `storage.secure` can name this value.
    const val KEY = "state:#auth"

    fun entry(id: String) = "auth#$id"
  }
}

/** `clear_prototype_storage` deletes a session here, and the prototypes showing it sign out. */
@InternalAutoMobilePrototypeApi
object PrototypeAuthSessions {
  private val shown = CopyOnWriteArrayList<PrototypeAuthModule>()

  internal fun add(module: PrototypeAuthModule) {
    shown.addIfAbsent(module)
  }

  internal fun remove(module: PrototypeAuthModule) {
    shown.remove(module)
  }

  /** The number of sessions deleted for [id]: 0 or 1. */
  fun clear(id: String, store: PrototypeAuthSessionStore): Int {
    val deleted = store.delete(id)
    shown.forEach { it.cleared(id) }
    return if (deleted) 1 else 0
  }
}

/** The open account chooser: what it lists, and how the user answers it. */
@InternalAutoMobilePrototypeApi
class PrototypeSignInChooser
internal constructor(
  val accounts: List<PrototypeAuthSession.Account>,
  private val answer: CompletableDeferred<String?>,
) {
  fun choose(accountId: String) {
    answer.complete(accountId)
  }

  fun cancel() {
    answer.complete(null)
  }
}

/** A module that takes effect only once the runtime can also write the call's result. */
@InternalAutoMobilePrototypeApi
interface PrototypeStagedCallModule : PrototypePlatformModule {
  /** Turns what the host queued for [call] into this module's own answer. */
  fun outcome(call: PlatformCall, outcome: PlatformCallResult): PlatformCallResult

  /** Where the runtime writes [call]'s result when the action has no `into`. */
  fun defaultInto(call: String): String

  /** Whether success removes `into` instead of writing the result there. */
  fun removesInto(call: String): Boolean

  /** Applies the change behind a success; an error means nothing changed. */
  fun commit(callId: String): PlatformError?

  fun discard(callId: String)
}

/**
 * The built-in fake identity provider (#4094), one instance per runtime. `auth.signIn` opens a
 * chooser of the spec's accounts, and the session survives a relaunch in [store] until it ends, the
 * user signs out or the host clears the prototype's storage. No real provider is ever asked, and
 * the token never leaves [store].
 */
@InternalAutoMobilePrototypeApi
@Suppress(
  "TooManyFunctions",
) // One seam for the runtime, one for the store and one for the chooser.
class PrototypeAuthModule(
  private val store: PrototypeAuthSessionStore,
  private val nowMs: () -> Long = System::currentTimeMillis,
  private val ids: PrototypeIdGenerator = SystemPrototypeIdGenerator,
  private val warn: (String) -> Unit = { Log.w("PrototypeAuth", it) },
  private val scope: CoroutineScope? = null,
) :
  PrototypePerRuntimeModule,
  PrototypeSpecAwareModule,
  PrototypeStagedCallModule,
  PrototypePlatformModeSource {
  override val name = "auth"
  override val capability = CAPABILITY
  override val supportsSimulation = true
  override val platformMode = PrototypePlatformReport.Mode.FAKE

  private sealed interface Change {
    class SignIn(val session: PrototypeAuthSession.Session) : Change

    data object SignOut : Change
  }

  private val lock = Any()
  private var specId: String? = null
  private var provider: PrototypeAuthSession.Provider? = null
  private var session: PrototypeAuthSession.Session? = null
  private var expiry: Job? = null
  private val staged = mutableMapOf<String, Change>()

  private val shownState = MutableStateFlow(PrototypeAuthSession.platformState(null))
  override val state: StateFlow<JsonObject> = shownState.asStateFlow()

  // A session that ended while the prototype was away is reported once something listens.
  private val expired = Channel<PlatformEvent>(Channel.UNLIMITED)
  override val events: Flow<PlatformEvent> = expired.receiveAsFlow()

  private val open = MutableStateFlow<PrototypeSignInChooser?>(null)

  /** The chooser the runtime's content draws, while `auth.signIn` waits for the user. */
  val chooser: StateFlow<PrototypeSignInChooser?> = open.asStateFlow()

  override fun session(scope: CoroutineScope) = PrototypeAuthModule(store, nowMs, ids, warn, scope)

  override fun availability() = PlatformAvailability.Ready

  /** Restores the stored session on the first call; later ones only follow the listed accounts. */
  override fun configure(spec: PrototypeSpec) {
    val block = spec.auth?.takeIf { name in spec.requires?.platform.orEmpty() }
    synchronized(lock) {
      val first = provider == null
      provider = block?.let(PrototypeAuthSession.Provider::of)
      val provider =
        provider
          ?: run {
            if (!first) hold(null)
            return
          }
      specId = spec.id
      if (first) {
        PrototypeAuthSessions.add(this)
        restore(spec.id, provider)
      } else
        session?.let {
          if (provider.account(it.userId) == null) end(spec.id)
        }
    }
  }

  private fun restore(id: String, provider: PrototypeAuthSession.Provider) {
    val stored = guarded("read") { store.load(id) }
    when (val restored = PrototypeAuthSession.restore(stored, provider, nowMs())) {
      PrototypeAuthSession.Restored.None -> Unit
      is PrototypeAuthSession.Restored.Valid -> hold(restored.session)
      PrototypeAuthSession.Restored.Dropped -> end(id)
      PrototypeAuthSession.Restored.Expired -> {
        end(id)
        expired.trySend(PlatformEvent(EXPIRED, JsonObject(emptyMap())))
      }
    }
  }

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    when (call.call) {
      SIGN_IN -> choose(call.callId)
      SIGN_OUT -> signOut(call.callId)
      else -> refused(PlatformErrorCode.UNSUPPORTED, "Unknown auth call ${call.call}")
    }

  override fun outcome(call: PlatformCall, outcome: PlatformCallResult): PlatformCallResult =
    when (outcome) {
      is PlatformCallResult.Failure -> {
        val failure =
          PrototypeAuthSession.failure(outcome.error.code.wireValue, outcome.error.message)
        failure(failure)
      }
      is PlatformCallResult.Success ->
        if (call.call == SIGN_OUT) signOut(call.callId) else signIn(call.callId, outcome.value)
    }

  /** Asks the user for an account, one sheet at a time, and signs that one in. */
  private suspend fun choose(callId: String): PlatformCallResult {
    val answer = CompletableDeferred<String?>()
    val chooser =
      synchronized(lock) { PrototypeSignInChooser(provider?.accounts.orEmpty(), answer) }
    if (!open.compareAndSet(null, chooser))
      return refused(PlatformErrorCode.TOO_MANY_IN_FLIGHT, "A sign-in is already open")
    val chosen =
      try {
        answer.await()
      } finally {
        open.compareAndSet(chooser, null)
      }
    return if (chosen == null) refused(PlatformErrorCode.CANCELLED, "Sign-in cancelled")
    else signIn(callId, JsonObject(mapOf("userId" to JsonPrimitive(chosen))))
  }

  private fun signIn(
    callId: String,
    result: JsonElement,
  ): PlatformCallResult =
    synchronized(lock) {
      val provider =
        provider ?: return refused(PlatformErrorCode.UNAVAILABLE, "The spec has no auth block")
      when (val answer = PrototypeAuthSession.signIn(result, provider, ids.next(), nowMs())) {
        is PrototypeAuthSession.SignIn.Refused -> failure(answer.failure)
        is PrototypeAuthSession.SignIn.Accepted -> {
          staged[callId] = Change.SignIn(answer.session)
          PlatformCallResult.Success(answer.result)
        }
      }
    }

  private fun signOut(callId: String): PlatformCallResult =
    synchronized(lock) {
      staged[callId] = Change.SignOut
      PlatformCallResult.Success(JsonObject(emptyMap()))
    }

  override fun defaultInto(call: String) = PrototypeAuthSession.DEFAULT_INTO

  override fun removesInto(call: String) = call == SIGN_OUT

  override fun commit(callId: String): PlatformError? =
    synchronized(lock) {
      val change = staged.remove(callId) ?: return null
      val id = specId ?: return null
      try {
        when (change) {
          is Change.SignIn -> {
            store.save(id, change.session.stored())
            hold(change.session)
          }
          Change.SignOut -> {
            store.delete(id)
            hold(null)
          }
        }
        null
      } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
        // A store may quote what it was given: only the exception's name is reported.
        val message = "session store write failed (${error.javaClass.simpleName})"
        warn(message)
        PlatformError(PlatformErrorCode.PLATFORM_ERROR, message)
      }
    }

  override fun discard(callId: String) {
    synchronized(lock) { staged.remove(callId) }
  }

  /** The host's `auth.sessionExpired`: the session ends as if its time were up. */
  override suspend fun simulate(event: PlatformEvent): Boolean {
    if (event.name != EXPIRED) return false
    require(event.data.isEmpty()) { "invalid_args: $EXPIRED carries no data" }
    synchronized(lock) {
      require(session != null) { "invalid_args: nobody is signed in, so no session can expire" }
      specId?.let(::end)
    }
    return true
  }

  /** The host deleted [id]'s stored session. */
  internal fun cleared(id: String) {
    synchronized(lock) { if (id == specId) hold(null) }
  }

  /** Dismissal keeps the stored session; only the timer and an open chooser end here. */
  override fun detach() {
    PrototypeAuthSessions.remove(this)
    synchronized(lock) {
      expiry?.cancel()
      expiry = null
      staged.clear()
    }
    open.value?.cancel()
  }

  override fun close() = detach()

  /**
   * Signs out and deletes the entry; a refused delete leaves one that has ended for the next
   * launch.
   */
  private fun end(id: String) {
    guarded("delete") { store.delete(id) }
    hold(null)
  }

  private fun hold(next: PrototypeAuthSession.Session?) {
    session = next
    expiry?.cancel()
    expiry = next?.let(::watch)
    shownState.value = PrototypeAuthSession.platformState(next)
  }

  /** Follows the wall clock in short steps: a delay doesn't count while the device sleeps. */
  private fun watch(held: PrototypeAuthSession.Session): Job? = scope?.launch {
    while (true) {
      val left = held.expiresAtMs - nowMs()
      if (left <= 0) break
      delay(left.coerceAtMost(EXPIRY_STEP_MS))
    }
    synchronized(lock) {
      if (session !== held) return@launch
      // `hold` cancels this job, which is past its last suspension.
      specId?.let(::end)
      expired.trySend(PlatformEvent(EXPIRED, JsonObject(emptyMap())))
    }
  }

  private fun <T> guarded(what: String, block: () -> T): T? =
    try {
      block()
    } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
      warn("session store $what failed (${error.javaClass.simpleName})")
      null
    }

  private fun failure(failure: PrototypeAuthSession.Failure) =
    refused(PlatformErrorCode.entries.first { it.wireValue == failure.code }, failure.message)

  private fun refused(code: PlatformErrorCode, message: String) =
    PlatformCallResult.Failure(PlatformError(code, message))

  companion object {
    const val CAPABILITY = "prototype_platform_auth_v1"
    const val SIGN_IN = "auth.signIn"
    const val SIGN_OUT = "auth.signOut"
    const val EXPIRED = "auth.sessionExpired"
    private const val EXPIRY_STEP_MS = 60_000L

    /** Lazy, so that registering the module touches neither the files nor the Keystore. */
    fun store(context: Context): PrototypeAuthSessionStore = SecurePrototypeAuthSessionStore {
      PrototypeSecureValueStores.inDirectory(
        prototypeStorageRoot(context.applicationContext.filesDir),
      )
    }

    fun keystoreBacked(context: Context) = PrototypeAuthModule(store(context))
  }
}
