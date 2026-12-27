package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.content.Context
import android.util.Log
import dev.jasonpearson.automobile.protocol.PrototypeIdGenerator
import dev.jasonpearson.automobile.protocol.PrototypePlatformReport
import dev.jasonpearson.automobile.protocol.PrototypePurchaseOutcome
import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.protocol.PrototypeStoreSession
import dev.jasonpearson.automobile.protocol.SystemPrototypeIdGenerator
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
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
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/** The purchases on screen, which `clear_prototype_storage` empties with their stored record. */
@InternalAutoMobilePrototypeApi object PrototypePurchases : PrototypeShownModules()

/** The open purchase sheet: what it offers, and how the user answers it. */
@InternalAutoMobilePrototypeApi
class PrototypePurchaseOffer
internal constructor(
  val item: PrototypeStoreSession.Item,
  private val answer: CompletableDeferred<Boolean>,
) {
  fun confirm() {
    answer.complete(true)
  }

  fun cancel() {
    answer.complete(false)
  }
}

/**
 * The built-in fake store (#4094), one instance per runtime. `commerce.purchase` opens a sheet for
 * one product of the spec's catalog, and what is bought survives a relaunch in [store] until it
 * ends, the host changes it or clears the prototype's storage. No store is ever asked and no money
 * moves.
 */
@InternalAutoMobilePrototypeApi
@Suppress("TooManyFunctions") // One seam for the runtime, one for the store and one for the sheet.
class PrototypeCommerceModule(
  private val store: PrototypeModuleStore,
  private val nowMs: () -> Long = System::currentTimeMillis,
  private val ids: PrototypeIdGenerator = SystemPrototypeIdGenerator,
  private val warn: (String) -> Unit = { Log.w("PrototypeCommerce", it) },
  private val scope: CoroutineScope? = null,
) :
  PrototypePerRuntimeModule,
  PrototypeSpecAwareModule,
  PrototypeStagedCallModule,
  PrototypeSimulatedModule,
  PrototypeStoredModule,
  PrototypePlatformModeSource {
  override val name = "commerce"
  override val capability = CAPABILITY
  override val supportsSimulation = true
  override val platformMode = PrototypePlatformReport.Mode.FAKE

  // The whole store is a fake; its mode says so.
  override val simulating = false

  private class Purchase(val productId: String, val outcome: PrototypePurchaseOutcome.Outcome)

  private val lock = Any()
  private var specId: String? = null
  private var catalog: PrototypeStoreSession.Catalog? = null
  private var session = PrototypeStoreSession.Session()
  private var expiry: Job? = null
  private val staged = mutableMapOf<String, Purchase>()
  private var simulatedEvent: JsonObject? = null

  private val shownState = MutableStateFlow(PrototypeStoreSession.platformState(session))
  override val state: StateFlow<JsonObject> = shownState.asStateFlow()

  // What ended while the prototype was away is reported once something listens.
  private val changes = Channel<PlatformEvent>(Channel.UNLIMITED)
  override val events: Flow<PlatformEvent> = changes.receiveAsFlow()

  private val open = MutableStateFlow<PrototypePurchaseOffer?>(null)

  /** The sheet the runtime's content draws, while `commerce.purchase` waits for the user. */
  val offer: StateFlow<PrototypePurchaseOffer?> = open.asStateFlow()

  override fun session(scope: CoroutineScope) =
    PrototypeCommerceModule(store, nowMs, ids, warn, scope)

  override fun availability() = PlatformAvailability.Ready

  /** Restores the stored purchases on the first call; later ones only follow the catalog. */
  override fun configure(spec: PrototypeSpec) {
    val block = spec.commerce?.takeIf { name in spec.requires?.platform.orEmpty() }
    synchronized(lock) {
      val first = catalog == null
      catalog = block?.let(PrototypeStoreSession::Catalog)
      val catalog =
        catalog
          ?: run {
            if (!first) hold(PrototypeStoreSession.Session())
            return
          }
      specId = spec.id
      if (first) {
        PrototypePurchases.add(this)
        guarded("read") { store.load(spec.id) }?.let { adopt(it, catalog) }
      } else {
        val listed = PrototypeStoreSession.listed(session, catalog)
        if (listed != session) keep(listed)
      }
    }
  }

  /** Holds the stored [text], less what the catalog no longer sells and what has ended. */
  private fun adopt(text: String, catalog: PrototypeStoreSession.Catalog) {
    val stored = PrototypeStoreSession.parse(text) ?: PrototypeStoreSession.Session()
    val listed = PrototypeStoreSession.listed(stored, catalog)
    if (listed.stored() == text) hold(listed) else keep(listed)
    endOver()
  }

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    when (call.call) {
      PURCHASE -> offer(call)
      RESTORE -> restore()
      else -> refused(PlatformErrorCode.UNSUPPORTED, "Unknown commerce call ${call.call}")
    }

  override fun outcome(call: PlatformCall, outcome: PlatformCallResult): PlatformCallResult {
    if (call.call != PURCHASE)
      return when (outcome) {
        is PlatformCallResult.Success -> restore()
        is PlatformCallResult.Failure -> {
          val cancelled = outcome.error.code == PlatformErrorCode.CANCELLED
          refused(
            if (cancelled) PlatformErrorCode.CANCELLED else PlatformErrorCode.PLATFORM_ERROR,
            outcome.error.message,
          )
        }
      }
    return stage(
      call,
      when (outcome) {
        is PlatformCallResult.Success -> PrototypeStoreSession.outcome(outcome.value, newId())
        is PlatformCallResult.Failure ->
          PrototypeStoreSession.failed(outcome.error.code.wireValue, outcome.error.message)
      },
    )
  }

  /** Offers the product, one sheet at a time, unless it can't be bought at all. */
  private suspend fun offer(call: PlatformCall): PlatformCallResult {
    val answer = CompletableDeferred<Boolean>()
    val offer =
      synchronized(lock) {
        val catalog = catalog ?: return noCatalog()
        PrototypeStoreSession.refusal(session, catalog, call.productId)?.let {
          return failure(it)
        }
        PrototypePurchaseOffer(checkNotNull(catalog.item(call.productId)), answer)
      }
    if (!open.compareAndSet(null, offer))
      return refused(PlatformErrorCode.TOO_MANY_IN_FLIGHT, "A purchase is already open")
    val confirmed =
      try {
        answer.await()
      } finally {
        open.compareAndSet(offer, null)
      }
    val outcome =
      if (confirmed)
        PrototypePurchaseOutcome.Outcome.Result(PrototypeStoreSession.PURCHASED, newId())
      else PrototypeStoreSession.failed(PrototypeStoreSession.CANCELLED, "Purchase cancelled")
    return stage(call, outcome)
  }

  /** What [outcome] would answer now; [commit] applies it to what is held by then. */
  private fun stage(
    call: PlatformCall,
    outcome: PrototypePurchaseOutcome.Outcome,
  ): PlatformCallResult =
    synchronized(lock) {
      val catalog = catalog ?: return noCatalog()
      val step = PrototypeStoreSession.buy(session, catalog, call.productId, outcome, nowMs())
      step.failure?.let {
        return failure(it)
      }
      staged[call.callId] = Purchase(call.productId, outcome)
      PlatformCallResult.Success(checkNotNull(step.result))
    }

  override fun commit(callId: String): PlatformError? =
    synchronized(lock) {
      val purchase = staged.remove(callId) ?: return null
      val id = specId ?: return null
      val catalog = catalog ?: return noCatalog().error
      val step =
        PrototypeStoreSession.buy(session, catalog, purchase.productId, purchase.outcome, nowMs())
      step.failure?.let {
        return failure(it).error
      }
      try {
        store.save(id, step.session.stored())
      } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
        // A store may quote what it was given: only the exception's name is reported.
        val message = "purchase store write failed (${error.javaClass.simpleName})"
        warn(message)
        return PlatformError(PlatformErrorCode.PLATFORM_ERROR, message)
      }
      hold(step.session)
      step.event?.let(::report)
      null
    }

  override fun discard(callId: String) {
    synchronized(lock) { staged.remove(callId) }
  }

  /** Reads the record again, so purchases a failed read hid at launch come back. */
  private fun restore(): PlatformCallResult =
    synchronized(lock) {
      val catalog = catalog ?: return noCatalog()
      val id = specId ?: return noCatalog()
      try {
        store.load(id)?.let { adopt(it, catalog) }
      } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
        val message = "purchase store read failed (${error.javaClass.simpleName})"
        warn(message)
        return refused(PlatformErrorCode.PLATFORM_ERROR, message)
      }
      PlatformCallResult.Success(PrototypeStoreSession.restored(session))
    }

  /** The host's `commerce.entitlementsChanged`; it is an event only when an entitlement changed. */
  override suspend fun simulate(event: PlatformEvent): Boolean {
    if (event.name != CHANGED) return false
    synchronized(lock) {
      val step =
        PrototypeStoreSession.simulate(
          session,
          requireNotNull(catalog) { "invalid_args: $NO_CATALOG" },
          event.data,
          nowMs(),
        )
      step.failure?.let {
        // The device logs a refused event, and its log names no transaction.
        val named = it.message.startsWith("No open transaction")
        val message = if (named) "no transaction with that id is open" else it.message
        throw IllegalArgumentException("invalid_args: $message")
      }
      if (step.session != session) keep(step.session)
      simulatedEvent = step.event
    }
    return true
  }

  override fun delivered(event: PlatformEvent): JsonObject? =
    synchronized(lock) { simulatedEvent.also { simulatedEvent = null } }

  /** The host stepped the prototype's clock: every subscription ends that much sooner. */
  internal fun advance(ms: Long) {
    synchronized(lock) {
      if (session.endsAtMs.isEmpty()) return
      val sooner = session.sooner(ms)
      if (!endOver(sooner)) keep(sooner)
    }
  }

  override fun cleared(id: String) {
    synchronized(lock) { if (id == specId) hold(PrototypeStoreSession.Session()) }
  }

  /** Dismissal keeps the record; only the timer and an open sheet end here. */
  override fun detach() {
    PrototypePurchases.remove(this)
    synchronized(lock) {
      expiry?.cancel()
      expiry = null
      staged.clear()
    }
    open.value?.cancel()
  }

  override fun close() = detach()

  /** Ends what is over in [from], reporting each; false when nothing is. */
  private fun endOver(from: PrototypeStoreSession.Session = session): Boolean {
    val (left, over) = PrototypeStoreSession.expire(from, nowMs())
    if (over.isEmpty()) return false
    keep(left)
    over.forEach(::report)
    return true
  }

  private fun report(change: JsonObject) {
    changes.trySend(PlatformEvent(CHANGED, change))
  }

  /** Holds [next] even when the store refuses it: the next launch then ends the same again. */
  private fun keep(next: PrototypeStoreSession.Session) {
    specId?.let { id -> guarded("write") { store.save(id, next.stored()) } }
    hold(next)
  }

  private fun hold(next: PrototypeStoreSession.Session) {
    session = next
    expiry?.cancel()
    expiry = next.endsAtMs.values.minOrNull()?.let(::watch)
    shownState.value = PrototypeStoreSession.platformState(next)
  }

  /** Follows the wall clock in short steps: a delay doesn't count while the device sleeps. */
  private fun watch(end: Long): Job? = scope?.launch {
    while (true) {
      val left = end - nowMs()
      if (left <= 0) break
      delay(left.coerceAtMost(EXPIRY_STEP_MS))
    }
    // `hold` cancels this job, which is past its last suspension.
    synchronized(lock) { endOver() }
  }

  private fun <T> guarded(what: String, block: () -> T): T? =
    try {
      block()
    } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
      warn("purchase store $what failed (${error.javaClass.simpleName})")
      null
    }

  private fun newId() = "txn-${ids.next()}"

  private val PlatformCall.productId: String
    get() = (args["productId"] as? JsonPrimitive)?.contentOrNull.orEmpty()

  private fun noCatalog() = refused(PlatformErrorCode.UNAVAILABLE, NO_CATALOG)

  private fun failure(failure: PrototypeStoreSession.Failure) =
    refused(PlatformErrorCode.entries.first { it.wireValue == failure.code }, failure.message)

  private fun refused(code: PlatformErrorCode, message: String) =
    PlatformCallResult.Failure(PlatformError(code, message))

  companion object {
    const val CAPABILITY = "prototype_platform_commerce_v1"
    const val PURCHASE = "commerce.purchase"
    const val RESTORE = "commerce.restore"
    const val CHANGED = "commerce.entitlementsChanged"
    private const val NO_CATALOG = "The spec has no commerce block"
    private const val EXPIRY_STEP_MS = 60_000L

    fun store(context: Context): PrototypeModuleStore =
      SecurePrototypeModuleStore.keystoreBacked("commerce", context)

    fun keystoreBacked(context: Context) = PrototypeCommerceModule(store(context))
  }
}
