package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeCastSimulator
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.Job
import kotlinx.coroutines.SupervisorJob
import kotlinx.coroutines.cancel
import kotlinx.coroutines.delay
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asSharedFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.update
import kotlinx.coroutines.launch
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.longOrNull

/** The players a cast session takes over, as the `media` module has them. Main thread only. */
internal interface PrototypeCastPlayback {
  /** Whether [player]'s source is one a receiver can fetch; null when there is no such player. */
  fun castable(player: String): Boolean?

  /** Plays [player] on the simulated receiver from here on; returns its position. */
  fun startCast(player: String): Long

  /** Moves the receiver to [positionMs]. */
  fun seekCast(player: String, positionMs: Long)

  /** Brings [player] back to this device, paused when [pause]; returns its position. */
  fun endCast(player: String, pause: Boolean): Long

  /** Told the player that went away while it was cast. */
  var onCastLost: ((String) -> Unit)?
}

/**
 * The `cast` module (#4091), with the simulated route only: no Google Cast or AirPlay sender. It has
 * no receiver until a host describes one with a simulated `cast.*` event; from then on a
 * `castButton` connects to [PrototypeCastSimulator.DEVICE], the `media` module's player plays on it
 * (a clock, no picture and no network), and the contract's events and state follow. Each runtime has
 * a session of its own.
 */
@InternalAutoMobilePrototypeApi
class PrototypeCastModule(private val main: CoroutineDispatcher? = null) :
  PrototypePlatformModule, PrototypePerRuntimeModule, PrototypeSimulatedModule {
  companion object {
    const val NAME = "cast"
    const val CAPABILITY = "prototype_platform_cast_v1"
    /** How long the simulated receiver takes to connect. */
    internal const val CONNECT_MS = 500L
    private const val EVENT_BUFFER = 16
  }

  override val name = NAME
  override val capability = CAPABILITY
  override val supportsSimulation = true

  private val simulator = PrototypeCastSimulator(PrototypeCastSimulator.GOOGLE_CAST)
  private val mutableState = MutableStateFlow(simulator.state)
  override val state = mutableState.asStateFlow()
  private val mutableEvents = MutableSharedFlow<PlatformEvent>(extraBufferCapacity = EVENT_BUFFER)
  override val events = mutableEvents.asSharedFlow()

  // Looked up on first use: a registered template is made where there may be no main dispatcher.
  private val dispatcher by lazy { main ?: Dispatchers.Main.immediate }
  private val ownerDelegate = lazy { CoroutineScope(SupervisorJob() + dispatcher) }
  private val owner by ownerDelegate
  private var playback: PrototypeCastPlayback? = null
  private var connecting: Job? = null
  @Volatile private var closed = false
  @Volatile private var carried: JsonObject? = null

  override val simulating: Boolean
    get() = simulator.simulating

  override fun availability(): PlatformAvailability =
    if (simulating) PlatformAvailability.Ready
    else PlatformAvailability.Unavailable("hardware_unavailable")

  override fun session(scope: CoroutineScope) = PrototypeCastModule(main)

  internal fun usePlayback(media: PrototypeCastPlayback) {
    playback = media
    media.onCastLost = { if (it == simulator.player) disconnect() }
  }

  /** The `castButton` of [player]: it connects the player, or ends the session there is. */
  internal fun press(player: String) {
    owner.launch {
      if (closed) return@launch
      if (simulator.inSession) disconnect() else connect(player)
    }
  }

  private fun connect(player: String) {
    if (simulator.status != PrototypeCastSimulator.NOT_CONNECTED) return
    val castable = playback?.castable(player) ?: return
    if (!castable) {
      send("sessionFailed", simulator.failed(player, "media_not_castable"))
      return
    }
    send("sessionStarting", simulator.starting(player))
    connecting = owner.launch {
      delay(CONNECT_MS)
      send("sessionStarted", simulator.started(playback?.startCast(player) ?: 0L))
    }
  }

  private fun disconnect(pause: Boolean = false) {
    if (!simulator.inSession) return
    connecting?.cancel()
    val position = playback?.endCast(simulator.player, pause) ?: 0L
    send("sessionEnded", simulator.ended(position))
  }

  private fun send(event: String, data: JsonObject) {
    publish()
    mutableEvents.tryEmit(PlatformEvent("$NAME.$event", data))
  }

  private fun publish() = mutableState.update { simulator.state }

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    withContext(dispatcher) {
      if (closed) return@withContext failure("cast is closed")
      when (call.call) {
        "cast.disconnect" -> disconnect()
        "cast.stop" -> disconnect(pause = true)
        "cast.setVolume" -> {
          if (simulator.status != PrototypeCastSimulator.CONNECTED)
            return@withContext failure("no receiver is connected")
          val volume = (call.args["volume"] as? JsonPrimitive)?.doubleOrNull ?: 1.0
          send("remoteVolume", simulator.volume(volume))
        }
        else ->
          return@withContext PlatformCallResult.Failure(
            PlatformError(PlatformErrorCode.UNSUPPORTED, "${call.call} isn't a cast call"),
          )
      }
      PlatformCallResult.Success(JsonObject(emptyMap()))
    }

  private fun failure(message: String) =
    PlatformCallResult.Failure(PlatformError(PlatformErrorCode.UNAVAILABLE, message))

  override suspend fun simulate(event: PlatformEvent): Boolean =
    withContext(dispatcher) {
      if (closed) return@withContext false
      val named = (event.data["player"] as? JsonPrimitive)?.contentOrNull
      val engages = event.name == "$NAME.sessionStarting" || event.name == "$NAME.sessionStarted"
      require(!engages || named == null || playback?.castable(named) != null) {
        "invalid_args: unknown_player: $named"
      }
      val before = simulator.player
      carried =
        try {
          simulator.simulate(event.name, event.data)
        } catch (refused: IllegalArgumentException) {
          throw IllegalArgumentException("invalid_args: ${refused.message}", refused)
        }
      connecting?.cancel()
      when (event.name) {
        "$NAME.sessionStarted" -> {
          playback?.startCast(simulator.player)
          (event.data["positionMs"] as? JsonPrimitive)?.longOrNull?.let {
            playback?.seekCast(simulator.player, it)
          }
        }
        "$NAME.sessionEnded",
        "$NAME.sessionFailed" ->
          if (before.isNotEmpty() && !simulator.inSession) playback?.endCast(before, pause = false)
      }
      publish()
      true
    }

  override fun delivered(event: PlatformEvent): JsonObject? = carried

  override fun detach() {
    closed = true
    if (ownerDelegate.isInitialized()) owner.cancel()
  }

  override fun close() = detach()
}
