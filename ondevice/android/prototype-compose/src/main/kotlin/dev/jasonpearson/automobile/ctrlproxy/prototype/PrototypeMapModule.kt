package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.content.Context
import android.view.View
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.LifecycleEventObserver
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** One live map: what the renderer needs from a map library, and nothing it does not. */
interface PrototypeMapSurface {
  /** The view the renderer hosts; the surface owns it until [release]. */
  val view: View

  /** Moves the camera as [command] says. Called on the main thread; may precede the first layout. */
  fun apply(command: PrototypeMapCommand)

  /** Replaces the drawn routes. */
  fun setRoutes(routes: List<PrototypeMapDrawnRoute>)

  /**
   * Where [coordinate] is inside [view], in pixels, or null while the map has no size or style
   * yet. The renderer draws markers over the view at these points.
   */
  fun project(coordinate: PrototypeMapCoordinate): PrototypeMapPoint?

  /** Called on the main thread whenever the camera moves, for a gesture and for [apply] alike. */
  fun setOnCameraMoved(listener: (() -> Unit)?)

  /** Frees the native map. Idempotent; the surface is unusable afterwards. */
  fun release()
}

/** A point in pixels inside a map view. */
data class PrototypeMapPoint(val x: Float, val y: Float)

/** A route resolved for drawing: [argb] is the colour after the theme. */
data class PrototypeMapDrawnRoute(
  val points: List<PrototypeMapCoordinate>,
  val widthDp: Double,
  val argb: Int,
)

sealed interface PrototypeMapCommand {
  /** Look at the camera's centre at its contract zoom, bearing and tilt. */
  data class MoveTo(val camera: PrototypeMapCamera) : PrototypeMapCommand

  /** Frame [bounds], already widened to a drawable span, with its padding in dp. */
  data class Fit(val bounds: PrototypeMapBounds) : PrototypeMapCommand
}

/** A map library behind the renderer. The only implementation that ships is MapLibre's. */
interface PrototypeMapEngine {
  /** The `backend` value this engine draws, as the contract names it. */
  val backend: String

  /**
   * Builds a surface for one `map` node. [style] says whether the spec asked for `streets`, which
   * this host cannot fetch. [lifecycle] is the host's: the surface follows it until released.
   */
  fun create(
    context: Context,
    lifecycle: Lifecycle,
    style: PrototypeMapStyle,
  ): PrototypeMapSurface
}

/**
 * The platform module a host registers to draw `map` nodes (#4098). It advertises the module's
 * own capability and its engine's backend capability, and only a host that registers it does: a
 * host without it refuses a spec with a `map` node as before. CtrlProxy never registers one.
 */
@InternalAutoMobilePrototypeApi
class PrototypeMapModule(internal val engine: PrototypeMapEngine) : PrototypePlatformModule {
  @Volatile
  internal var closed = false
    private set

  override val name = "map"
  override val capability = CAPABILITY
  override val additionalCapabilities = setOf(backendCapability(engine.backend))
  override val events = emptyFlow<PlatformEvent>()
  override val state = MutableStateFlow(JsonObject(emptyMap())).asStateFlow()

  override fun availability() =
    if (closed) PlatformAvailability.Unavailable("Map module closed") else PlatformAvailability.Ready

  internal fun session() = PrototypeMapModule(engine)

  /** The contract has no `map.*` calls; the module exists to draw nodes and take a simulated tap. */
  override suspend fun call(call: PlatformCall): PlatformCallResult =
    PlatformCallResult.Failure(PlatformError(PlatformErrorCode.UNSUPPORTED, "Unknown call"))

  /**
   * A simulated `map.markerTap` needs the tapped marker's id: the runtime runs the handlers
   * through the path a real tap takes, so `markerId` is filled the same way.
   */
  override suspend fun simulate(event: PlatformEvent): Boolean =
    !closed && event.name == PrototypeMap.MARKER_TAP_EVENT && markerId(event.data) != null

  override fun close() {
    closed = true
  }

  companion object {
    const val CAPABILITY = "prototype_platform_map_v1"

    fun backendCapability(backend: String) = "prototype_platform_map_${backend}_v1"

    /** The id a `map.markerTap` event names, or null when it names none a marker can have. */
    internal fun markerId(data: JsonObject): String? =
      (data[PrototypeMap.MARKER_ID] as? JsonPrimitive)
        ?.takeIf { it.isString }
        ?.content
        ?.takeIf { it.isNotBlank() && it.length <= MAX_MARKER_ID_LENGTH }

    /** The contract's cap on an authored marker id (`mapMarkers.id`, 256 characters). */
    internal const val MAX_MARKER_ID_LENGTH = 256
  }
}

/**
 * Decides what a surface is told, so a library call happens only when the spec's camera or fit
 * changed or the map was first laid out: the iOS renderer's `updateCamera`, as pure code.
 */
internal class PrototypeMapViewport {
  private var camera: PrototypeMapCamera? = null
  private var bounds: PrototypeMapBounds? = null
  private var sized = false

  /**
   * The commands for [model] given whether the view has a size yet. Nothing is drawn before it has
   * one; the first sized call, and [force], repeat the camera and fit already chosen.
   */
  fun plan(model: PrototypeMapModel, hasSize: Boolean, force: Boolean = false): List<PrototypeMapCommand> {
    if (!hasSize) return emptyList()
    val repeat = force || !sized
    sized = true
    val commands = mutableListOf<PrototypeMapCommand>()
    if (model.camera != camera || repeat) {
      camera = model.camera
      model.camera?.let { commands += PrototypeMapCommand.MoveTo(it) }
    }
    if (model.bounds != bounds || repeat) {
      bounds = model.bounds
      model.bounds?.let { commands += PrototypeMapCommand.Fit(PrototypeMapGeometry.framed(it)) }
    }
    return commands
  }
}

/**
 * Forwards a host lifecycle to a map view in the order a native map requires, and ends it exactly
 * once. A rotation recreates the activity, so the composition releases this one and the next
 * composition builds its own: nothing here outlives the view.
 */
@InternalAutoMobilePrototypeApi
class PrototypeMapLifecycle(private val target: Target) {
  interface Target {
    fun onStart()

    fun onResume()

    fun onPause()

    fun onStop()

    fun onDestroy()
  }

  private enum class Phase {
    CREATED,
    STARTED,
    RESUMED,
    RELEASED,
  }

  private var phase = Phase.CREATED
  private var followed: Lifecycle? = null
  private val observer = LifecycleEventObserver { _, event ->
    when (event) {
      Lifecycle.Event.ON_START -> start()
      Lifecycle.Event.ON_RESUME -> resume()
      Lifecycle.Event.ON_PAUSE -> pause()
      Lifecycle.Event.ON_STOP -> stop()
      else -> Unit
    }
  }

  val released: Boolean
    get() = phase == Phase.RELEASED

  /** Follows [lifecycle], replaying the events up to its current state, until [release]. */
  fun follow(lifecycle: Lifecycle) {
    if (released || followed != null) return
    followed = lifecycle
    lifecycle.addObserver(observer)
  }

  fun start() {
    if (phase == Phase.CREATED) {
      phase = Phase.STARTED
      target.onStart()
    }
  }

  fun resume() {
    if (phase == Phase.CREATED) start()
    if (phase == Phase.STARTED) {
      phase = Phase.RESUMED
      target.onResume()
    }
  }

  fun pause() {
    if (phase == Phase.RESUMED) {
      phase = Phase.STARTED
      target.onPause()
    }
  }

  fun stop() {
    pause()
    if (phase == Phase.STARTED) {
      phase = Phase.CREATED
      target.onStop()
    }
  }

  /** Stops what is running, then destroys. Stops following; later events do nothing. */
  fun release() {
    if (phase == Phase.RELEASED) return
    followed?.removeObserver(observer)
    followed = null
    stop()
    phase = Phase.RELEASED
    target.onDestroy()
  }
}

/** The contract's zoom and MapLibre's differ by one level (256-point against 512-point tiles). */
@InternalAutoMobilePrototypeApi
object PrototypeMapZoom {
  fun toNative(zoom: Double): Double = PrototypeMapGeometry.nativeZoom(zoom)

  fun toContract(nativeZoom: Double): Double = PrototypeMapGeometry.contractZoom(nativeZoom)
}
