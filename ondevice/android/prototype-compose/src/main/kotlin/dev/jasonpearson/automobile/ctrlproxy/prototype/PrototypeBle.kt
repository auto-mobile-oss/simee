package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeBleSimulator
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.flow.filter
import kotlinx.coroutines.flow.onEach
import kotlinx.coroutines.launch
import kotlinx.coroutines.flow.update
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.longOrNull

/**
 * A host's real Bluetooth radio behind the `ble` module (#4095), for one prototype: its links and
 * subscriptions are its own. It answers as [PrototypeBleSimulator] does, with the same words.
 */
@InternalAutoMobilePrototypeApi
interface PrototypeBleRadio {
  /** `/platform/ble`. */
  val state: StateFlow<JsonObject>

  /** `ble.adapter`, `ble.connection` and `ble.notification`, as the radio reports them. */
  val events: Flow<PlatformEvent>

  /** Unavailable when the device or the app has no radio to use at all. */
  fun availability(): PlatformAvailability

  /**
   * Asks for the permission `ble.<name>` needs, outside the call's deadline. Null when the call can
   * go on, else why it can't.
   */
  suspend fun authorize(name: String): PrototypeBleSimulator.Answer.Failure?

  /** `ble.<name>`; a scan answers after its `durationMs`. */
  suspend fun call(name: String, args: JsonObject): PrototypeBleSimulator.Answer

  /** Ends every link and subscription. */
  fun disconnectAll()

  /** A prototype's own radio. */
  fun session(): PrototypeBleRadio

  fun close()
}

/**
 * The `ble` module (#4095). Without a [radio] every call answers `unavailable`
 * (`hardware_unavailable`); with one, the device's Bluetooth answers. A host's simulated
 * `ble.adapter` takes the radio's place, and from then on [PrototypeBleSimulator] answers,
 * permission or not, until `{}` gives it back. Each runtime has peripherals, links and subscriptions
 * of its own, and they go with it.
 */
@InternalAutoMobilePrototypeApi
class PrototypeBleModule
private constructor(private val radio: PrototypeBleRadio?, scope: CoroutineScope?) :
  PrototypePlatformModule,
  PrototypePerRuntimeModule,
  PrototypeSimulatedModule,
  PrototypePromptingModule {
  constructor(radio: PrototypeBleRadio? = null) : this(radio, null)

  companion object {
    const val CAPABILITY = "prototype_platform_ble_v1"
    private const val DEFAULT_SCAN_MS = 2_000L
  }

  override val name = "ble"
  override val capability = CAPABILITY
  private val simulator = PrototypeBleSimulator()
  private val mutableState = MutableStateFlow(simulator.state)
  @Volatile private var closed = false
  // What the event being simulated delivers: the runtime asks right after `simulate`, under its lock.
  @Volatile private var carried: JsonObject? = null
  private val changes = radio?.let { scope?.launch { it.state.collect { publish() } } }

  override val state: StateFlow<JsonObject> = mutableState.asStateFlow()

  /** The radio's; the runtime delivers what the host makes itself. */
  override val events: Flow<PlatformEvent> =
    radio?.events?.filter { !simulating }?.onEach { publish() } ?: emptyFlow()
  override val supportsSimulation = true
  override val simulating: Boolean
    get() = simulator.simulating

  override fun availability(): PlatformAvailability =
    if (simulating) PlatformAvailability.Ready
    else radio?.availability() ?: PlatformAvailability.Unavailable("hardware_unavailable")

  override suspend fun authorize(call: PlatformCall): PlatformCallResult? =
    if (simulating || closed) null
    else radio?.authorize(call.call.substringAfter('.'))?.result()

  override suspend fun call(call: PlatformCall): PlatformCallResult {
    val name = call.call.substringAfter('.')
    val real = radio
    if (real != null && !simulating) return real.call(name, call.args).result()
    val answer = simulator.call(name, call.args)
    publish()
    if (name != "scan" || answer is PrototypeBleSimulator.Answer.Failure) return answer.result()
    val duration = (call.args["durationMs"] as? JsonPrimitive)?.longOrNull ?: DEFAULT_SCAN_MS
    val scan = simulator.beginScan()
    try {
      publish()
      delay(duration)
      // The host may have changed the peripherals, or turned the adapter off, meanwhile.
      return simulator.call(name, call.args).result()
    } finally {
      simulator.endScan(scan)
      publish()
    }
  }

  override suspend fun simulate(event: PlatformEvent): Boolean {
    if (closed) return false
    val wasSimulating = simulating
    carried =
      try {
        simulator.simulate(event.name, event.data)
      } catch (refused: IllegalArgumentException) {
        throw IllegalArgumentException("invalid_args: ${refused.message}", refused)
      }
    // The simulated adapter takes the radio's place, links and all.
    if (!wasSimulating && simulating) radio?.disconnectAll()
    publish()
    return true
  }

  override fun delivered(event: PlatformEvent): JsonObject? = carried

  override fun session(scope: CoroutineScope) = PrototypeBleModule(radio?.session(), scope)

  override fun detach() {
    closed = true
    changes?.cancel()
    simulator.clear()
    radio?.close()
    publish()
  }

  override fun close() = detach()

  private fun publish() = mutableState.update {
    if (radio == null || simulating || closed) simulator.state else radio.state.value
  }

  private fun PrototypeBleSimulator.Answer.result(): PlatformCallResult =
    when (this) {
      is PrototypeBleSimulator.Answer.Value -> PlatformCallResult.Success(value)
      is PrototypeBleSimulator.Answer.Failure ->
        PlatformCallResult.Failure(
          PlatformError(PlatformErrorCode.entries.first { it.wireValue == code }, reason),
        )
    }
}
