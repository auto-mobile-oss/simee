package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.util.Log
import dev.jasonpearson.automobile.protocol.PrototypeLocationEventSummary
import dev.jasonpearson.automobile.prototype.*
import kotlin.math.*
import kotlinx.coroutines.*
import kotlinx.coroutines.flow.*
import kotlinx.coroutines.selects.select
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import kotlinx.serialization.json.*

/** A platform reading. Optional measurements stay absent when the provider did not report them. */
@Suppress("LongParameterList") // One reading carries the contract fields without invented defaults.
data class LocationFix(
  val latitude: Double,
  val longitude: Double,
  val accuracyM: Double,
  val timestampMs: Long,
  val approximate: Boolean = false,
  val altitudeM: Double? = null,
  val speedMps: Double? = null,
  val bearingDeg: Double? = null,
) {
  @Suppress("ComplexCondition") // Each reported field has its own reference reducer range.
  fun valid(): Boolean =
    latitude.inRange(-90.0, 90.0) &&
      longitude.inRange(-180.0, 180.0) &&
      accuracyM.inRange(0.0, Double.MAX_VALUE) &&
      timestampMs in 0..9_007_199_254_740_991L &&
      (altitudeM == null || altitudeM.inRange(-20_000.0, 100_000.0)) &&
      (speedMps == null || speedMps.inRange(0.0, 1000.0)) &&
      (bearingDeg == null || bearingDeg.inRange(0.0, 360.0))

  fun json(): JsonObject = buildJsonObject {
    put("latitude", latitude)
    put("longitude", longitude)
    put("accuracyM", accuracyM)
    put("timestampMs", timestampMs)
    put("approximate", approximate)
    altitudeM?.let { put("altitudeM", it) }
    speedMps?.let { put("speedMps", it) }
    bearingDeg?.let { put("bearingDeg", it) }
  }

  /** A fine grant must not leak a precise reading through an approximate request. */
  fun coarse(): LocationFix =
    copy(
      latitude = round(latitude * 100) / 100,
      longitude = round(longitude * 100) / 100,
      accuracyM = max(accuracyM, 1500.0),
      approximate = true,
      altitudeM = null,
      speedMps = null,
      bearingDeg = null,
    )
}

private fun Double.inRange(min: Double, max: Double) = isFinite() && this in min..max

enum class PrototypeLocationGrant {
  NONE,
  APPROXIMATE,
  PRECISE,
}

enum class PrototypeLocationAccuracy {
  PRECISE,
  APPROXIMATE,
}

/** Asks the user for location. Only `location.request` calls it (#5556). */
interface PrototypeLocationPrompt {
  /** Answers at once, with no dialog, when the user refused for good. Cancelling ends the wait. */
  suspend fun request(accuracy: PrototypeLocationAccuracy): PrototypePermissionOutcome

  /** A surface's own prompt, with its own denial history. */
  fun session(): PrototypeLocationPrompt = this

  fun close()
}

/** Permission is read for each operation; implementations propagate cancellation and denial. */
interface PrototypeLocationSource {
  /** Null where nothing can ask, such as an overlay: without a grant a request is then denied. */
  val prompt: PrototypeLocationPrompt?
    get() = null

  val grant: PrototypeLocationGrant
  val servicesEnabled: StateFlow<Boolean>

  suspend fun current(accuracy: PrototypeLocationAccuracy, maxAgeMs: Long): LocationFix?

  fun updates(
    accuracy: PrototypeLocationAccuracy,
    minIntervalMs: Long,
    minDistanceM: Double,
  ): Flow<LocationFix>

  fun close()
}

/** A controllable source with no Android, clock or process access. */
class FakePrototypeLocationSource : PrototypeLocationSource {
  override var prompt: PrototypeLocationPrompt? = null
  override var grant = PrototypeLocationGrant.PRECISE
  override val servicesEnabled = MutableStateFlow(true)
  var fix: LocationFix? = null
  var read: suspend (PrototypeLocationAccuracy, Long) -> LocationFix? = { _, _ -> fix }
  val readings = MutableSharedFlow<LocationFix>()
  var closed = false
  var activeSubscriptions = 0
    private set

  override suspend fun current(accuracy: PrototypeLocationAccuracy, maxAgeMs: Long) =
    read(accuracy, maxAgeMs)

  override fun updates(
    accuracy: PrototypeLocationAccuracy,
    minIntervalMs: Long,
    minDistanceM: Double,
  ): Flow<LocationFix> = flow {
    activeSubscriptions++
    try {
      readings.collect { emit(it) }
    } finally {
      activeSubscriptions--
    }
  }

  override fun close() {
    closed = true
  }
}

/** Foreground location subscription policy; defaults keep the most frequent updates at one Hz. */
data class PrototypeLocationConfig(
  val accuracy: PrototypeLocationAccuracy = PrototypeLocationAccuracy.PRECISE,
  val minIntervalMs: Long = 1000,
  val minDistanceM: Double = 0.0,
) {
  companion object {
    fun of(block: JsonObject) =
      PrototypeLocationConfig(
        accuracy(block["accuracy"]),
        block["minIntervalMs"]?.jsonPrimitive?.longOrNull ?: 1000,
        block["minDistanceM"]?.jsonPrimitive?.doubleOrNull ?: 0.0,
      )

    fun accuracy(value: JsonElement?) =
      if ((value as? JsonPrimitive)?.content == "approximate") PrototypeLocationAccuracy.APPROXIMATE
      else PrototypeLocationAccuracy.PRECISE
  }
}

/** LocationManager-backed calls and foreground-only updates; delivered events contain no fix. */
@Suppress("TooManyFunctions") // One subscription state machine owns calls, filtering and teardown.
class PrototypeLocationModule(
  private val source: PrototypeLocationSource,
  private val clock: () -> Long = { System.nanoTime() / 1_000_000 },
  scope: CoroutineScope? = null,
  private val warn: (String) -> Unit = { Log.w("PrototypeLocation", it) },
) : PrototypePlatformModule, PrototypeSimulatedModule, PrototypePromptingModule {
  companion object {
    const val CAPABILITY = "prototype_platform_location_v1"
    private const val UPDATED = "location.updated"
    private const val POSITION_INTERVAL_MS = 1000L
  }

  private val moduleScope by lazy {
    scope ?: CoroutineScope(SupervisorJob() + Dispatchers.Main.immediate)
  }
  override val name = "location"
  override val capability = CAPABILITY
  private val mutableState = MutableStateFlow(buildJsonObject { put("servicesEnabled", false) })
  private val mutableEvents = MutableSharedFlow<PlatformEvent>()
  private var servicesJob: Job? = null
  private var updatesJob: Job? = null
  private var closed = false
  private var config: PrototypeLocationConfig? = null
  // The grant the live subscription was set up under; a later grant re-registers updates.
  private var subscribedGrant: PrototypeLocationGrant? = null
  private val resubscribes = MutableStateFlow(0)
  private val prompt = source.prompt?.session()
  private val prompting = Mutex()
  // How many prompts ended without a grant; requests that waited for one share its answer.
  @Volatile private var refusals = 0
  override val events = mutableEvents.asSharedFlow()
  // A fix from the host stands in for the device's, permission and services included (#4049).
  private val simulation = MutableStateFlow<LocationFix?>(null)
  private var simulated: LocationFix?
    get() = simulation.value
    set(value) {
      simulation.value = value
    }

  private var lastReal: JsonObject? = null
  override val supportsSimulation = true
  override val simulating: Boolean
    get() = simulated != null

  override val state: StateFlow<JsonObject>
    get() {
      if (!closed && servicesJob == null) {
        publishServices(source.servicesEnabled.value)
        servicesJob =
          moduleScope.launch(start = CoroutineStart.UNDISPATCHED) {
            source.servicesEnabled.collect { publishServices(it) }
          }
      }
      return mutableState.asStateFlow()
    }

  // Calls check permission and services together, preserving the typed disabled reason.
  override fun availability() = PlatformAvailability.Ready

  /**
   * Asks for the permission when the user may still give it. As on iOS, a surface's `location`
   * block never prompts: its updates start once a `location.request` or a `permissions.request`
   * brought the grant. An approximate grant is enough, so it isn't asked to become a precise one.
   */
  override suspend fun authorize(call: PlatformCall): PlatformCallResult? {
    val prompt = prompt ?: return null
    if (call.call != "location.request" || answersWithoutPrompt()) return null
    if (!source.servicesEnabled.value) return disabled()
    val accuracy = PrototypeLocationConfig.accuracy(call.args["accuracy"])
    val seen = refusals
    return prompting.withLock {
      when {
        answersWithoutPrompt() -> null
        refusals != seen -> denied()
        else -> ask(prompt, accuracy)
      }
    }
  }

  private fun answersWithoutPrompt() =
    closed || simulated != null || source.grant != PrototypeLocationGrant.NONE

  private suspend fun ask(
    prompt: PrototypeLocationPrompt,
    accuracy: PrototypeLocationAccuracy,
  ): PlatformCallResult? {
    val outcome = prompt.request(accuracy)
    return when {
      outcome == PrototypePermissionOutcome.Cancelled ->
        failure(PlatformErrorCode.CANCELLED, "Location permission prompt cancelled")
      answersWithoutPrompt() -> null
      outcome == PrototypePermissionOutcome.Busy ->
        failure(PlatformErrorCode.TOO_MANY_IN_FLIGHT, "Another permission prompt is open")
      else -> {
        refusals++
        denied()
      }
    }
  }

  override suspend fun call(call: PlatformCall): PlatformCallResult {
    if (call.call != "location.request")
      return failure(PlatformErrorCode.UNSUPPORTED, "Unknown location call")
    if (closed) return failure(PlatformErrorCode.UNAVAILABLE, "Location source closed")
    simulated?.let {
      val accuracy = PrototypeLocationConfig.accuracy(call.args["accuracy"])
      return PlatformCallResult.Success(normalize(it, accuracy).json())
    }
    if (source.grant == PrototypeLocationGrant.NONE) return denied()
    if (!source.servicesEnabled.value) return disabled()
    val accuracy = effectiveAccuracy(PrototypeLocationConfig.accuracy(call.args["accuracy"]))
    // A successful permission check proves a grant the update subscription may have missed.
    resubscribeOnGrantChange()
    val reading =
      try {
        currentUnlessDisabled(accuracy, call.args["maxAgeMs"]?.jsonPrimitive?.longOrNull ?: 0)
      } catch (error: SecurityException) {
        warn("Location permission denied: ${error.javaClass.simpleName}")
        return denied()
      }
    if (reading !is Reading.Fix || !source.servicesEnabled.value) return disabled()
    val fix = reading.fix
    if (source.grant == PrototypeLocationGrant.NONE) return denied()
    if (fix == null) return failure(PlatformErrorCode.TIMEOUT, "No current location fix")
    if (!fix.valid()) return failure(PlatformErrorCode.PLATFORM_ERROR, "Invalid location fix")
    val value = normalize(fix, accuracy).json()
    lastReal = value
    publishFix(value)
    return PlatformCallResult.Success(value)
  }

  /**
   * `location.updated` with a fix's fields as the event's data, of which only `latitude` and
   * `longitude` are needed. It holds until one with no data, which goes back to the device's own.
   */
  override suspend fun simulate(event: PlatformEvent): Boolean {
    if (event.name != UPDATED || closed) return false
    state
    if (event.data.isEmpty()) {
      simulated = null
      val real = lastReal
      if (real != null) publishFix(real) else mutableState.update { JsonObject(it - "current") }
      return true
    }
    val fix = simulatedFix(event.data)
    simulated = fix
    publishFix(shown(fix).json())
    return true
  }

  override fun delivered(event: PlatformEvent): JsonObject? = simulated?.let {
    PrototypeLocationEventSummary.of(shown(it).json())
  }

  private fun shown(fix: LocationFix) =
    normalize(fix, config?.accuracy ?: PrototypeLocationAccuracy.PRECISE)

  /** Pending reads end with `disabled` as soon as services turn off, not at the call timeout. */
  private suspend fun currentUnlessDisabled(
    accuracy: PrototypeLocationAccuracy,
    maxAgeMs: Long,
  ): Reading = coroutineScope {
    val read = async(start = CoroutineStart.UNDISPATCHED) { source.current(accuracy, maxAgeMs) }
    val off = async(start = CoroutineStart.UNDISPATCHED) { source.servicesEnabled.first { !it } }
    try {
      select {
        read.onAwait { Reading.Fix(it) }
        off.onAwait { Reading.Disabled }
      }
    } finally {
      read.cancel()
      off.cancel()
    }
  }

  private sealed interface Reading {
    data class Fix(val fix: LocationFix?) : Reading

    data object Disabled : Reading
  }

  fun startUpdates(config: PrototypeLocationConfig) {
    if (this.config == config && updatesJob?.isActive == true) {
      // Same surface config: keep the subscription unless the grant changed since it started.
      resubscribeOnGrantChange()
      return
    }
    stopUpdates()
    this.config = config
    if (closed) return
    updatesJob =
      moduleScope.launch(start = CoroutineStart.UNDISPATCHED) {
        // Restart on service toggle, releasing the provider while location services are disabled,
        // and on a grant change, registering the provider once permission arrives.
        combine(source.servicesEnabled, resubscribes) { enabled, _ -> enabled }
          .collectLatest { enabled ->
            publishServices(enabled)
            subscribedGrant = source.grant
            if (!enabled || subscribedGrant == PrototypeLocationGrant.NONE) return@collectLatest
            collectUpdates(config)
          }
      }
  }

  /**
   * Where a `map` with `showUserLocation` draws the user (#4683), or null while there is nothing to
   * draw: services are off, or the app does not hold the permission. It never asks for it, and
   * changes neither this module's state nor its events. The grant is read when collection starts
   * and for each fix, so collect it again after a prompt. A host's simulated fix is drawn as it is.
   */
  @OptIn(ExperimentalCoroutinesApi::class)
  internal fun position(): Flow<LocationFix?> = simulation.flatMapLatest { fix ->
    when {
      closed -> flowOf(null)
      fix != null -> flowOf(normalize(fix, PrototypeLocationAccuracy.PRECISE))
      source.grant == PrototypeLocationGrant.NONE -> flowOf(null)
      else -> source.servicesEnabled.flatMapLatest { if (it) devicePosition() else flowOf(null) }
    }
  }

  private fun devicePosition(): Flow<LocationFix?> =
    source
      .updates(effectiveAccuracy(PrototypeLocationAccuracy.PRECISE), POSITION_INTERVAL_MS, 0.0)
      .filter { it.valid() }
      .map { fix ->
        if (source.grant == PrototypeLocationGrant.NONE) null
        else normalize(fix, PrototypeLocationAccuracy.PRECISE)
      }
      .catch { error ->
        // The grant or the source went away; a map without the dot is still a map. Never log a fix.
        if (error is CancellationException || error !is RuntimeException) throw error
        warn("User position unavailable: ${error.javaClass.simpleName}")
        emit(null)
      }

  /** Starts the surface's updates when the permission has arrived since they were set up. */
  internal fun resubscribeOnGrantChange() {
    if (updatesJob?.isActive == true && source.grant != subscribedGrant) resubscribes.value++
  }

  private suspend fun collectUpdates(config: PrototypeLocationConfig) {
    val accuracy = effectiveAccuracy(config.accuracy)
    var delivered: LocationFix? = null
    var deliveredAt = 0L
    try {
      source.updates(accuracy, config.minIntervalMs, config.minDistanceM).collect { fix ->
        if (!fix.valid() || source.grant == PrototypeLocationGrant.NONE) return@collect
        if (simulated != null) return@collect
        val value = normalize(fix, accuracy)
        val now = clock()
        val previous = delivered
        if (
          previous != null &&
            (now - deliveredAt < config.minIntervalMs ||
              distance(previous, value) < config.minDistanceM)
        )
          return@collect
        delivered = value
        deliveredAt = now
        val json = value.json()
        lastReal = json
        publishFix(json)
        mutableEvents.emit(
          PlatformEvent(UPDATED, checkNotNull(PrototypeLocationEventSummary.of(json))),
        )
      }
    } catch (error: SecurityException) {
      warn("Location updates permission denied: ${error.javaClass.simpleName}")
    } catch (error: CancellationException) {
      throw error
    } catch (@Suppress("TooGenericExceptionCaught") error: RuntimeException) {
      // A failing provider must not cancel the renderer's parent scope. Never log a fix.
      warn("Location updates failed: ${error.javaClass.simpleName}")
    }
  }

  fun stopUpdates() {
    updatesJob?.cancel()
    updatesJob = null
    config = null
    subscribedGrant = null
  }

  /** Each shown surface owns its own filters, state and subscription, sharing only the source. */
  internal fun session(scope: CoroutineScope) = PrototypeLocationModule(source, clock, scope, warn)

  internal fun detach() {
    closed = true
    prompt?.close()
    stopUpdates()
    servicesJob?.cancel()
  }

  override fun close() {
    detach()
    source.close()
  }

  private fun effectiveAccuracy(requested: PrototypeLocationAccuracy) =
    if (source.grant == PrototypeLocationGrant.APPROXIMATE) PrototypeLocationAccuracy.APPROXIMATE
    else requested

  private fun normalize(fix: LocationFix, requested: PrototypeLocationAccuracy) =
    if (effectiveAccuracy(requested) == PrototypeLocationAccuracy.APPROXIMATE || fix.approximate)
      fix.coarse()
    else fix

  private fun publishFix(fix: JsonObject) {
    mutableState.update { JsonObject(it + ("current" to fix)) }
  }

  private fun publishServices(enabled: Boolean) {
    mutableState.update { JsonObject(it + ("servicesEnabled" to JsonPrimitive(enabled))) }
  }

  private fun denied() = failure(PlatformErrorCode.PERMISSION_DENIED, "Location permission denied")

  private fun disabled() =
    failure(PlatformErrorCode.UNAVAILABLE, "Location services disabled", "disabled")

  private fun failure(code: PlatformErrorCode, message: String, reason: String? = null) =
    PlatformCallResult.Failure(PlatformError(code, message, reason))

  private fun distance(a: LocationFix, b: LocationFix): Double {
    val radians = PI / 180
    val lat = sin((b.latitude - a.latitude) * radians / 2).pow(2)
    val lon = sin((b.longitude - a.longitude) * radians / 2).pow(2)
    val arc = lat + cos(a.latitude * radians) * cos(b.latitude * radians) * lon
    return 6_371_000 * 2 * asin(sqrt(arc.coerceIn(0.0, 1.0)))
  }
}

private val FIX_KEYS =
  setOf(
    "latitude",
    "longitude",
    "accuracyM",
    "timestampMs",
    "approximate",
    "altitudeM",
    "speedMps",
    "bearingDeg",
  )

/** A host's fix, checked as a provider's is; what it leaves out gets an ordinary value. */
private fun simulatedFix(data: JsonObject): LocationFix {
  val unknown = data.keys - FIX_KEYS
  require(unknown.isEmpty()) {
    "invalid_args: location.updated has no ${unknown.joinToString()}; it takes ${FIX_KEYS.joinToString()}"
  }
  fun number(key: String): Double? =
    data[key]?.let {
      requireNotNull((it as? JsonPrimitive)?.takeUnless { value -> value.isString }?.doubleOrNull) {
        "invalid_args: $key must be a number"
      }
    }
  fun needed(key: String) =
    requireNotNull(number(key)) { "invalid_args: a simulated location needs $key" }
  val approximate =
    data["approximate"]?.let {
      requireNotNull(
        (it as? JsonPrimitive)?.takeUnless { value -> value.isString }?.booleanOrNull,
      ) {
        "invalid_args: approximate must be true or false"
      }
    }
  val fix =
    LocationFix(
      needed("latitude"),
      needed("longitude"),
      number("accuracyM") ?: 5.0,
      number("timestampMs")?.toLong() ?: System.currentTimeMillis(),
      approximate ?: false,
      number("altitudeM"),
      number("speedMps"),
      number("bearingDeg"),
    )
  require(fix.valid()) { "invalid_args: a value of the simulated location is out of range" }
  return fix
}
