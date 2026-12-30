package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.CoroutineStart
import kotlinx.coroutines.FlowPreview
import kotlinx.coroutines.Job
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.debounce
import kotlinx.coroutines.flow.flow
import kotlinx.coroutines.launch
import kotlinx.serialization.json.JsonObject

/**
 * A module whose state the host can set (#4049); it keeps simulated values until told otherwise.
 */
@InternalAutoMobilePrototypeApi
interface PrototypeSimulatedModule {
  /** Whether what the module shows and answers now came from the host. */
  val simulating: Boolean

  /** What the simulated [event] carries, as a real one would; null delivers no event. */
  fun delivered(event: PlatformEvent): JsonObject?
}

/**
 * One runtime's view of a status module (`battery`, `power`, `audio`, `connectivity`). The readings
 * come from the shared [module]; a simulated change shows in this prototype alone and holds, over
 * later readings, until one with no data goes back to the device's own (#4049).
 */
@OptIn(FlowPreview::class)
internal class PrototypeStatusSession(
  private val module: PrototypePlatformModule,
  private val debounceMs: Long,
  private val scope: CoroutineScope,
) : PrototypePlatformModule by module, PrototypePerRuntimeModule, PrototypeSimulatedModule {
  private val changed = "${module.name}.changed"
  private val override = DeviceStatusOverride(platform = "android")
  private val shown = MutableStateFlow(JsonObject(emptyMap()))
  private var readings: Job? = null
  private var closed = false
  // The value the last event carried, so the debounced flow does not repeat a simulated one.
  @Volatile private var lastEvent: JsonObject? = null

  override val simulating: Boolean
    get() = synchronized(override) { override.mode == DeviceStatusMode.FAKE }

  /** The shared source starts on the first read, not when the module is registered. */
  override val state: StateFlow<JsonObject>
    get() {
      start()
      return shown.asStateFlow()
    }

  override val events: Flow<PlatformEvent> = flow {
    val values = state
    lastEvent = values.value
    values.debounce(debounceMs).collect { value ->
      if (value != lastEvent) {
        lastEvent = value
        emit(PlatformEvent(changed, value))
      }
    }
  }

  override suspend fun simulate(event: PlatformEvent): Boolean {
    if (event.name != changed || closed) return false
    start()
    synchronized(override) {
      val before = override.mode
      if (event.data.isEmpty()) {
        override.mode(DeviceStatusMode.REAL)
      } else {
        override.mode(DeviceStatusMode.FAKE)
        val refused = override.seed(name, event.data)
        if (refused != null) {
          override.mode(before)
          throw IllegalArgumentException("invalid_args: ${refused.message}")
        }
      }
      publish()
      lastEvent = shown.value
    }
    return true
  }

  override fun delivered(event: PlatformEvent): JsonObject = shown.value

  override fun session(scope: CoroutineScope) = PrototypeStatusSession(module, debounceMs, scope)

  override fun detach() {
    closed = true
    readings?.cancel()
    readings = null
  }

  /** The source belongs to the registered module, which other prototypes may still use. */
  override fun close() = detach()

  private fun start() {
    if (closed || readings != null) return
    val source = module.state
    record(source.value)
    readings = scope.launch(start = CoroutineStart.UNDISPATCHED) { source.collect { record(it) } }
  }

  private fun record(reading: JsonObject) =
    synchronized(override) {
      override.reading(reading)
      publish()
    }

  private fun publish() {
    override.shown?.let { shown.value = it }
  }
}
