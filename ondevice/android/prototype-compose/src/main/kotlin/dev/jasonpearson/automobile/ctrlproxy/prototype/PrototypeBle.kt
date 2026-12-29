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
import kotlinx.coroutines.flow.update
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.longOrNull

/**
 * The `ble` module (#4095). It has no radio: every call answers `unavailable` (`hardware_unavailable`)
 * until a host describes peripherals with a simulated `ble.adapter`, and from then on
 * [PrototypeBleSimulator] answers, permission or not. Each runtime has peripherals, links and
 * subscriptions of its own, and they go with it.
 */
@InternalAutoMobilePrototypeApi
class PrototypeBleModule :
  PrototypePlatformModule, PrototypePerRuntimeModule, PrototypeSimulatedModule {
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

  override val state: StateFlow<JsonObject> = mutableState.asStateFlow()

  /** Only the host makes events here, and the runtime delivers those itself. */
  override val events: Flow<PlatformEvent> = emptyFlow()
  override val supportsSimulation = true
  override val simulating: Boolean
    get() = simulator.simulating

  override fun availability(): PlatformAvailability =
    if (simulating) PlatformAvailability.Ready
    else PlatformAvailability.Unavailable("hardware_unavailable")

  override suspend fun call(call: PlatformCall): PlatformCallResult {
    val name = call.call.substringAfter('.')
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
    carried =
      try {
        simulator.simulate(event.name, event.data)
      } catch (refused: IllegalArgumentException) {
        throw IllegalArgumentException("invalid_args: ${refused.message}", refused)
      }
    publish()
    return true
  }

  override fun delivered(event: PlatformEvent): JsonObject? = carried

  override fun session(scope: CoroutineScope) = PrototypeBleModule()

  override fun detach() {
    closed = true
    simulator.clear()
    publish()
  }

  override fun close() = detach()

  private fun publish() = mutableState.update { simulator.state }

  private fun PrototypeBleSimulator.Answer.result(): PlatformCallResult =
    when (this) {
      is PrototypeBleSimulator.Answer.Value -> PlatformCallResult.Success(value)
      is PrototypeBleSimulator.Answer.Failure ->
        PlatformCallResult.Failure(
          PlatformError(PlatformErrorCode.entries.first { it.wireValue == code }, reason),
        )
    }
}
