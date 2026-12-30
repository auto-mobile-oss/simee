package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeDataPointer
import dev.jasonpearson.automobile.protocol.PrototypePlatformAction
import dev.jasonpearson.automobile.protocol.PrototypePlatformCalls
import dev.jasonpearson.automobile.prototype.*
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.collect
import kotlinx.serialization.json.JsonObject

/** A module that asks the user for a permission before some of its calls. */
interface PrototypePromptingModule {
  /**
   * Shows the prompt [call] needs and waits for the answer, outside the call's deadline, which
   * covers what follows. Null when the call can go on, else why it can't. Cancelling ends the wait.
   */
  suspend fun authorize(call: PlatformCall): PlatformCallResult?
}

/**
 * Runtime-owned subscriptions and calls; all mutations and callbacks execute under the host lock.
 */
@Suppress("LongParameterList") // Every collaborator is a seam the runtime and tests inject.
internal class PrototypePlatformDispatcher(
  private val registry: PrototypePlatformRegistry,
  private val scope: CoroutineScope,
  private val exclusively: suspend (suspend () -> Unit) -> Unit,
  private val newId: () -> String,
  private val clock: () -> Long,
  private val complete: suspend (Pending, PlatformCallResult) -> Unit,
  private val superseded: suspend (Pending, PlatformError) -> Unit,
  private val deliver: suspend (String, JsonObject, Boolean) -> Unit,
  private val publish: (String, JsonObject) -> Unit,
  private val warn: (String) -> Unit,
  private val limiter: PrototypeRequestLimiter,
  monotonicMs: () -> Long = { System.nanoTime() / 1_000_000L },
) {
  class Pending(
    val id: String,
    val action: PrototypePlatformAction,
    val startedAt: Long,
    val eventContext: JsonObject?,
    /** The node whose action made the call, when one node owns it (the feedback log's `nodeId`). */
    val nodeId: String? = null,
    /** The resolved arguments, kept so the feedback log can name the effect or sound. */
    val args: JsonObject? = null,
  ) {
    var clipboardBytes: Int = 0
    /** The host chose the result, by queuing it or by setting what the module answers (#4049). */
    var simulated: Boolean = false
    /** The prototype or its host ended the call; no follow-up runs. A user's cancel is a result. */
    var ended: Boolean = false
    lateinit var job: Job
  }

  private val rateLimiter = PrototypePlatformRateLimiter(monotonicMs)
  internal val outcomes = PrototypePlatformOutcomes()
  private val pending = linkedMapOf<String, Pending>()
  private val subscriptions = mutableListOf<Job>()
  @Volatile private var closed = false
  private var subscribed = false

  fun inFlightByModule(): Map<String, Int> =
    synchronized(pending) {
      pending.values.groupingBy { it.action.call.substringBefore('.') }.eachCount()
    }

  fun subscribe() {
    if (subscribed || closed) return
    subscribed = true
    for (module in registry.modules) {
      // The host already publishes measured device state and debounced events under this lock;
      // the realtime sink publishes its own state and events inside the same lock (#14269).
      if (module is PrototypeDeviceModule || module is PrototypeRealtimeModule) continue
      subscriptions +=
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
          module.state.collect { state -> exclusively { if (!closed) publish(module.name, state) } }
        }
      subscriptions +=
        scope.launch(start = CoroutineStart.UNDISPATCHED) {
          module.events.collect { event ->
            exclusively {
              deliverEvent(module, event, simulated = false)
            }
          }
        }
    }
  }

  /** Called only by the host under the same lock as real event delivery. */
  suspend fun simulate(event: PlatformEvent): Boolean {
    if (closed) return false
    val module = registry.module(event.name) ?: return false
    if (!module.simulate(event)) return false
    // The realtime module delivers a simulated frame through its own sink, routes and all, in
    // order with real frames (#14269); its state here is always empty and must not be published.
    if (module is PrototypeRealtimeModule) return true
    if (module !is PrototypeSimulatedModule) {
      deliverEvent(module, event, simulated = true)
      return true
    }
    val data = module.delivered(event)
    if (data != null) deliverEvent(module, PlatformEvent(event.name, data), simulated = true)
    else publish(module.name, module.state.value)
    return true
  }

  fun queueCallOutcome(call: String, outcome: JsonObject) {
    val module = requireNotNull(registry.module(call)) { "No module registered for $call" }
    require(module.supportsSimulation) {
      "unsupported: platform module does not support simulation"
    }
    if (module is PrototypeScriptedResultModule) {
      outcome["result"]?.let { module.checkScripted(call, it) }
    }
    synchronized(pending) {
      check(!closed) { "Prototype is inactive" }
      outcomes.enqueue(call, outcome)
    }
  }

  private suspend fun deliverEvent(
    module: PrototypePlatformModule,
    event: PlatformEvent,
    simulated: Boolean,
  ) {
    if (closed || PrototypePlatformCalls.eventOwner(event.name) != module.name) return
    publish(module.name, module.state.value)
    deliver(event.name, event.data, simulated)
  }

  suspend fun start(
    action: PrototypePlatformAction,
    args: JsonObject?,
    invalid: String? = null,
    eventContext: JsonObject? = null,
    nodeId: String? = null,
  ) {
    val call = Pending(newId(), action, clock(), eventContext, nodeId, args)
    if (closed) return
    call.clipboardBytes =
      (args?.get("text") as? kotlinx.serialization.json.JsonPrimitive)
        ?.content
        ?.toByteArray(Charsets.UTF_8)
        ?.size ?: 0
    // As for a request, the newest call wins even when it can't start (#5642).
    val older = supersede(action.into)
    val refusal = refusal(action, args, invalid)
    if (refusal != null) {
      complete(call, refusal)
      return
    }
    rateLimiter.recordAdmission(action.call)
    val registered =
      synchronized(pending) {
        if (closed) false
        else {
          val scripted = outcomes.consume(action.call)
          call.simulated = scripted != null
          call.job =
            scope.launch(start = CoroutineStart.LAZY) {
              if (scripted != null)
                exclusively { settle(call, scriptedResult(call, args, scripted)) }
              else {
                // A sheet or a sensor the older call holds is free only once that call has ended.
                withTimeoutOrNull(SUPERSEDED_END_MS) { older.joinAll() }
                runCall(call, action, checkNotNull(args))
              }
            }
          pending[call.id] = call
          true
        }
      }
    if (registered) call.job.start() else limiter.release()
  }

  /**
   * Ends the calls that write to a path overlapping [into], without their writes or follow-ups, and
   * returns their jobs, which may still be ending.
   */
  private suspend fun supersede(into: String?): List<Job> {
    if (into == null) return emptyList()
    val older =
      synchronized(pending) {
        pending.values
          .filter { old ->
            old.action.into?.let { PrototypeDataPointer.overlaps(it, into) } == true
          }
          .onEach { pending.remove(it.id) }
      }
    for (call in older) {
      call.ended = true
      call.job.cancel()
      limiter.release()
      superseded(
        call,
        PlatformError(PlatformErrorCode.CANCELLED, "Superseded by a newer call to $into"),
      )
    }
    return older.map { it.job }
  }

  /** Why a call cannot start, or null once it holds a limiter slot. */
  private fun refusal(
    action: PrototypePlatformAction,
    args: JsonObject?,
    invalid: String?,
  ): PlatformCallResult? {
    if (invalid != null || args == null) {
      return failure(PlatformErrorCode.INVALID_ARGS, invalid ?: "Invalid arguments")
    }
    val invalidArgs = PrototypePlatformCalls.argumentsError(action.call, args)
    if (invalidArgs != null) return failure(PlatformErrorCode.INVALID_ARGS, invalidArgs.message)
    rateLimiter.refusal(action.call)?.let {
      return it
    }
    if (limiter.tryAcquire()) return null
    return failure(
      PlatformErrorCode.TOO_MANY_IN_FLIGHT,
      "At most $MAX_IN_FLIGHT platform calls can be in flight",
    )
  }

  private suspend fun runCall(call: Pending, action: PrototypePlatformAction, args: JsonObject) {
    val module = registry.module(action.call)
    val result =
      try {
        // The time a prompt is open must not run into the deadline of what comes after it.
        val refused =
          (module as? PrototypePromptingModule)?.authorize(PlatformCall(call.id, action.call, args))
        call.simulated = (module as? PrototypeSimulatedModule)?.simulating == true
        val deadline = deadlineMs(action)
        if (refused != null) refused
        else if (deadline == null) invokeModule(registry, call, action, args)
        else
          withTimeoutOrNull(deadline) { invokeModule(registry, call, action, args) }
            ?: failure(PlatformErrorCode.TIMEOUT, "Platform call timed out")
      } catch (cancelled: CancellationException) {
        call.ended = true
        withContext(NonCancellable) {
          exclusively {
            settle(call, failure(PlatformErrorCode.CANCELLED, "Platform call cancelled"))
          }
        }
        throw cancelled
      } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
        // A module may throw anything; the call reports it as a platform error.
        warn("Platform call ${action.call} failed: ${error.message}")
        failure(PlatformErrorCode.PLATFORM_ERROR, error.message ?: "Platform call failed")
      }
    exclusively { settle(call, result) }
  }

  /**
   * A queued outcome as the call gets it, since what it means can depend on the call: a queued pick
   * names media items (#4055), and a queued sign-in or purchase still takes effect (#4094).
   */
  private fun scriptedResult(
    call: Pending,
    args: JsonObject?,
    scripted: PlatformCallResult,
  ): PlatformCallResult {
    val asked = PlatformCall(call.id, call.action.call, args ?: JsonObject(emptyMap()))
    return when (val module = registry.module(call.action.call)) {
      is PrototypeStagedCallModule -> module.outcome(asked, scripted)
      is PrototypeScriptedResultModule ->
        if (scripted is PlatformCallResult.Success) module.scripted(asked, scripted.value)
        else scripted
      else -> scripted
    }
  }

  private suspend fun settle(call: Pending, result: PlatformCallResult) {
    if (call.action.call == "clipboard.paste" && result is PlatformCallResult.Success) {
      call.clipboardBytes =
        ((result.value as? JsonObject)?.get("text") as? kotlinx.serialization.json.JsonPrimitive)
          ?.content
          ?.toByteArray(Charsets.UTF_8)
          ?.size ?: 0
    }
    if (synchronized(pending) { pending.remove(call.id) } != null) {
      limiter.release()
      if (!closed) complete(call, result)
    }
  }

  /** Called under the interaction lock, before the old runtime is removed. */
  suspend fun cancel() {
    val calls =
      synchronized(pending) {
        outcomes.clear()
        pending.values.toList().also { pending.clear() }
      }
    calls.forEach {
      it.ended = true
      it.job.cancel()
      limiter.release()
    }
    for (call in calls) complete(
      call,
      failure(PlatformErrorCode.CANCELLED, "Prototype ended or was replaced"),
    )
  }

  fun close() {
    val calls =
      synchronized(pending) {
        closed = true
        outcomes.clear()
        pending.values.toList().also { pending.clear() }
      }
    subscriptions.forEach { it.cancel() }
    calls.forEach {
      it.ended = true
      it.job.cancel()
      limiter.release()
    }
    if (calls.isNotEmpty())
      scope.launch(NonCancellable) {
        exclusively {
          for (call in calls) complete(
            call,
            failure(PlatformErrorCode.CANCELLED, "Prototype closed"),
          )
        }
      }
  }

  companion object {
    /**
     * How long a call waits for the ones it superseded to end, when a module ignores the cancel.
     */
    private const val SUPERSEDED_END_MS = 2_000L

    val MAX_IN_FLIGHT = PrototypePlatformCalls.maxInFlight
    val DEFAULT_TIMEOUT_MS = PrototypePlatformCalls.defaultTimeoutMs

    /**
     * How long a call may take, or null to wait. A permission dialog, the account chooser and the
     * purchase sheet wait for the user even with a `timeoutMs`: an elapsed deadline must not report
     * an error while the user can still answer. The share sheet waits too, unless the action sets
     * `timeoutMs`: the default is far shorter than choosing where to share. Teardown still ends
     * them all. The prompt of a [PrototypePromptingModule] comes before the deadline starts.
     */
    fun deadlineMs(action: PrototypePlatformAction): Long? =
      when (action.call) {
        "permissions.request",
        PrototypeAuthModule.SIGN_IN,
        PrototypeCommerceModule.PURCHASE -> null
        "share.open" -> action.timeoutMs?.toLong()
        else -> (action.timeoutMs ?: DEFAULT_TIMEOUT_MS).toLong()
      }

    fun failure(code: PlatformErrorCode, message: String) =
      PlatformCallResult.Failure(PlatformError(code, message.take(512)))
  }
}

private suspend fun invokeModule(
  registry: PrototypePlatformRegistry,
  call: PrototypePlatformDispatcher.Pending,
  action: PrototypePlatformAction,
  args: JsonObject,
): PlatformCallResult {
  val module =
    registry.module(action.call)
      ?: return PrototypePlatformDispatcher.failure(
        PlatformErrorCode.UNSUPPORTED,
        "No module registered for ${action.call}",
      )
  val needed = PrototypePlatformCalls.callCapability(action.call)
  if (needed != null && needed != module.capability && needed !in module.callCapabilities) {
    return PrototypePlatformDispatcher.failure(
      PlatformErrorCode.UNSUPPORTED,
      "${action.call} needs $needed, which the ${module.name} module here doesn't have",
    )
  }
  return when (val available = module.availability()) {
    is PlatformAvailability.Unavailable ->
      PrototypePlatformDispatcher.failure(PlatformErrorCode.UNAVAILABLE, available.reason)
    is PlatformAvailability.NeedsPermission ->
      PrototypePlatformDispatcher.failure(
        PlatformErrorCode.PERMISSION_DENIED,
        "Missing permissions: ${available.names.sorted().joinToString()}",
      )
    PlatformAvailability.Ready -> module.call(PlatformCall(call.id, action.call, args))
  }
}
