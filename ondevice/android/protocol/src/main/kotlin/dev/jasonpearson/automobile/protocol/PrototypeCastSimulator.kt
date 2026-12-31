package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.doubleOrNull

/**
 * The simulated cast route (#4091): one receiver, [DEVICE], speaking this platform's [protocol],
 * and the `/platform/cast` state of a session on it. It moves no media. The twin of Swift's
 * `PrototypeCastSimulator`.
 */
class PrototypeCastSimulator(val protocol: String) {
  /** Whether a host has described routes or a session; until then there are none. */
  var simulating = false
    private set

  var status = UNAVAILABLE
    private set

  /** The player of the session, or empty. */
  var player = ""
    private set

  private var device = ""
  private var volume = 1.0

  val inSession
    get() = status == CONNECTING || status == CONNECTED

  val state: JsonObject
    get() = buildJsonObject {
      put("state", JsonPrimitive(status))
      put("deviceName", JsonPrimitive(device))
      if (inSession) put("protocol", JsonPrimitive(protocol))
      val offered = if (status == NOT_CONNECTED || inSession) listOf(protocol) else emptyList()
      put("protocols", JsonArray(offered.map(::JsonPrimitive)))
      put("player", JsonPrimitive(player))
      put("volume", JsonPrimitive(volume))
    }

  /** A connection to the receiver began: `cast.sessionStarting`. */
  fun starting(player: String, device: String = DEVICE): JsonObject {
    status = CONNECTING
    this.player = player
    this.device = device
    return session()
  }

  /** The receiver has the media: `cast.sessionStarted`. */
  fun started(positionMs: Long): JsonObject {
    status = CONNECTED
    return session(positionMs)
  }

  /** The session is over: `cast.sessionEnded`. */
  fun ended(positionMs: Long): JsonObject = session(positionMs).also { reset() }

  /** `cast.sessionFailed`: the player could not be cast, and no session is on. */
  fun failed(player: String, reason: String): JsonObject = buildJsonObject {
    reset()
    put("player", JsonPrimitive(player))
    put("reason", JsonPrimitive(reason))
    put("protocol", JsonPrimitive(protocol))
  }

  /** `cast.remoteVolume`. */
  fun volume(value: Double): JsonObject {
    volume = value.coerceIn(0.0, 1.0)
    return buildJsonObject { put("volume", JsonPrimitive(volume)) }
  }

  /**
   * A host's `cast.*` event: it must carry what a real one does and follow from the state now.
   * Returns the data the event delivers; an [IllegalArgumentException] leaves the state untouched.
   */
  fun simulate(event: String, data: JsonObject): JsonObject {
    val name =
      requireNotNull(PrototypeCastEvents.decode(event, data)) { "$event has no such data" }.name
    data.text("protocol")?.let {
      require(it == protocol) { "this platform casts with $protocol, not $it" }
    }
    val named = data.text("player")
    val another = inSession && named != null && named != player
    when (name) {
      "routesChanged" -> routes(data.text("state").orEmpty(), data.number("routeCount"))
      "sessionStarting" -> {
        require(!inSession) { "a session is on: end it first" }
        starting(named.orEmpty(), data.text("deviceName").orEmpty())
      }
      "sessionStarted" -> {
        require(!another) { "the session is $player's" }
        status = CONNECTED
        player = named.orEmpty()
        device = data.text("deviceName").orEmpty()
      }
      "sessionEnded" -> {
        require(inSession && !another) { "there is no session of ${named.orEmpty()} to end" }
        reset()
      }
      "sessionFailed" -> {
        require(!another) { "the session is $player's" }
        if (inSession) reset()
      }
      "remoteVolume" -> {
        require(status == CONNECTED) { "no receiver is connected" }
        volume = data.number("volume")
      }
    }
    simulating = true
    return data
  }

  private fun routes(to: String, count: Double) {
    if (inSession) {
      require(to == status && count >= 1) {
        "a session is on: end it with cast.sessionEnded or cast.sessionFailed first"
      }
      return
    }
    require(to != CONNECTING && to != CONNECTED) { "$to follows from a session event" }
    require(if (to == NOT_CONNECTED) count >= 1 else count == 0.0) {
      "routeCount is at least 1 when $NOT_CONNECTED, and 0 otherwise"
    }
    status = to
  }

  private fun reset() {
    status = NOT_CONNECTED
    player = ""
    device = ""
  }

  private fun session(positionMs: Long? = null) = buildJsonObject {
    put("player", JsonPrimitive(player))
    put("protocol", JsonPrimitive(protocol))
    put("deviceName", JsonPrimitive(device))
    positionMs?.let { put("positionMs", JsonPrimitive(it)) }
  }

  private fun JsonObject.text(key: String) = (get(key) as? JsonPrimitive)?.contentOrNull

  private fun JsonObject.number(key: String) = (get(key) as? JsonPrimitive)?.doubleOrNull ?: 0.0

  companion object {
    /** The simulated receiver's name. */
    const val DEVICE = "Simulated TV"
    const val GOOGLE_CAST = "googleCast"
    const val AIRPLAY = "airplay"
    const val UNAVAILABLE = "unavailable"
    const val NOT_CONNECTED = "notConnected"
    const val CONNECTING = "connecting"
    const val CONNECTED = "connected"
  }
}
