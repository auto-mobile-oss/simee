package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.runtime.Immutable
import dev.jasonpearson.automobile.protocol.PrototypeAction
import dev.jasonpearson.automobile.protocol.PrototypeDataPointer
import dev.jasonpearson.automobile.protocol.PrototypeEmitAction
import dev.jasonpearson.automobile.protocol.PrototypeMapNode
import dev.jasonpearson.automobile.protocol.PrototypeModeValue
import dev.jasonpearson.automobile.protocol.PrototypePlatformAction
import dev.jasonpearson.automobile.protocol.PrototypeRequestAction
import dev.jasonpearson.automobile.protocol.PrototypeScalar
import dev.jasonpearson.automobile.protocol.PrototypeSetDataAction
import dev.jasonpearson.automobile.protocol.PrototypeStartTimerAction
import kotlin.math.abs
import kotlin.math.floor
import kotlin.math.round
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.doubleOrNull
import kotlinx.serialization.json.put

@Immutable data class PrototypeMapCoordinate(val lat: Double, val lng: Double)

@Immutable
data class PrototypeMapCamera(
  val center: PrototypeMapCoordinate,
  val zoom: Double,
  val bearing: Double,
  val tilt: Double,
) {
  /**
   * Stable write-back precision: coordinates 6 decimals, zoom 2, bearing and tilt 1, halves away
   * from zero as on iOS. A bearing of 360 is 0, which is how a map reads it back.
   */
  val rounded: PrototypeMapCamera
    get() =
      PrototypeMapCamera(
        PrototypeMapCoordinate(rounded(center.lat, 1e6), rounded(center.lng, 1e6)),
        rounded(zoom, 100.0),
        rounded(bearing, 10.0).let { if (it == 360.0) 0.0 else it },
        rounded(tilt, 10.0),
      )

  /** What `onCameraIdle` writes to `/data`. */
  val value: JsonObject
    get() = buildJsonObject {
      put("lat", center.lat)
      put("lng", center.lng)
      put("zoom", zoom)
      put("bearing", bearing)
      put("tilt", tilt)
    }

  private fun rounded(value: Double, scale: Double): Double {
    val size = floor(abs(value * scale) + 0.5) / scale
    return if (value < 0 && size > 0) -size else size
  }
}

@Immutable
data class PrototypeMapMarker(
  val id: String,
  val coordinate: PrototypeMapCoordinate,
  val title: String,
  /** A Material icon name, or null; [asset] wins when both are set. */
  val icon: String?,
  val asset: String?,
  val heading: Double,
  val animateMs: Int,
  val row: Map<String, PrototypeScalar>,
  val index: Int,
  val alias: String,
)

@Immutable
data class PrototypeMapRoute(
  val points: List<PrototypeMapCoordinate>,
  val width: Double,
  val color: PrototypeModeValue?,
)

/**
 * The box a `fit` frames: south/north in degrees latitude, west/east in longitude. [east] is past
 * 180 when the points lie on both sides of the antimeridian, so `east - west` is their span.
 */
@Immutable
data class PrototypeMapBounds(
  val south: Double,
  val north: Double,
  val west: Double,
  val east: Double,
  val padding: Double,
)

@Immutable
data class PrototypeMapModel(
  val camera: PrototypeMapCamera?,
  val markers: List<PrototypeMapMarker>,
  val routes: List<PrototypeMapRoute>,
  val bounds: PrototypeMapBounds?,
  val showUserLocation: Boolean,
  /** Why the map cannot be drawn (a limit the data crossed); the other fields are then empty. */
  val error: String? = null,
) {
  val summary: String
    get() =
      "Map, ${markers.size} ${if (markers.size == 1) "marker" else "markers"}, " +
        "${routes.size} ${if (routes.size == 1) "route" else "routes"}"
}

/**
 * What this host draws for `mapStyle`. No tile source is bundled and the contract names none, so
 * every style is the plain one; `streets` is asked for something this host cannot fetch and says so
 * with the "Offline map" chip, as iOS does without network consent.
 */
@Immutable data class PrototypeMapStyle(val offlineChip: Boolean)

/**
 * A `map` node read against the current `/data` (#4098): the camera, markers, routes and fit
 * bounds, the twin of the iOS renderer's `PrototypeMapModel.swift`. Pure, so JVM tests cover it.
 */
internal object PrototypeMap {
  const val MAX_MARKERS = 500
  const val MAX_POINTS = 2000
  const val FIT_PADDING_DP = 32.0

  const val MARKER_TAP_EVENT = "map.markerTap"
  const val MARKER_ID = "markerId"

  fun style(requested: String?) = PrototypeMapStyle(offlineChip = requested == "streets")

  fun model(node: PrototypeMapNode, data: JsonObject?): PrototypeMapModel =
    try {
      val markers = markers(node, data)
      val routes = routes(node, data)
      val points =
        when (node.fit) {
          "markers" -> markers.map { it.coordinate }
          "route" -> routes.flatMap { it.points }
          else -> emptyList()
        }
      PrototypeMapModel(
        camera = camera(node.camera, data),
        markers = markers,
        routes = routes,
        bounds = PrototypeMapGeometry.bounds(points),
        showUserLocation = node.showUserLocation == true,
      )
    } catch (error: PrototypeMapLimitException) {
      PrototypeMapModel(null, emptyList(), emptyList(), null, false, error.message)
    }

  /** The camera of the node: inline numbers, or the object `/data` holds at `camera.data`. */
  fun camera(raw: JsonObject?, data: JsonObject?): PrototypeMapCamera? {
    var fields = raw
    (raw?.get("data") as? JsonPrimitive)?.contentOrNull?.let {
      fields = PrototypeDataPointer.resolve(data, it) as? JsonObject
    }
    val source = fields ?: return null
    val center = PrototypeMapJson.coordinate(source) ?: return null
    val zoom = PrototypeMapJson.number(source["zoom"])?.takeIf { it in 0.0..22.0 } ?: return null
    val bearing = PrototypeMapJson.optionalNumber(source, "bearing", 0.0..360.0) ?: return null
    val tilt = PrototypeMapJson.optionalNumber(source, "tilt", 0.0..60.0) ?: return null
    return PrototypeMapCamera(center, zoom, bearing, tilt)
  }

  private fun markers(node: PrototypeMapNode, data: JsonObject?): List<PrototypeMapMarker> {
    val definition = node.markers ?: return emptyList()
    val pointer = PrototypeMapJson.text(definition["path"]) ?: return emptyList()
    val alias = PrototypeMapJson.text(definition["as"]) ?: return emptyList()
    val markers = mutableListOf<PrototypeMapMarker>()
    val ids = HashSet<String>()
    PrototypeMapJson.rows(pointer, data).forEachIndexed { index, item ->
      val row = item as? JsonObject ?: return@forEachIndexed
      val marker =
        marker(definition, PrototypeMapJson.binding(alias, row, index), row, index, alias)
      if (marker != null) {
        if (markers.size >= MAX_MARKERS) {
          throw PrototypeMapLimitException("Map marker limit exceeded ($MAX_MARKERS)")
        }
        // A marker's identity is its id string: two rows may not share one, as on iOS.
        if (!ids.add(marker.id)) {
          throw PrototypeMapLimitException("Duplicate marker id \"${marker.id}\"")
        }
        markers += marker
      }
    }
    return markers
  }

  /** One row as a marker, or null when its coordinate is missing or off the globe. */
  private fun marker(
    definition: JsonObject,
    binding: PrototypeRowBinding,
    row: JsonObject,
    index: Int,
    alias: String,
  ): PrototypeMapMarker? {
    fun field(key: String) = binding.interpolate(PrototypeMapJson.text(definition[key]).orEmpty())
    fun finite(key: String) = field(key).toDoubleOrNull()?.takeIf { it.isFinite() }
    val point = PrototypeMapJson.coordinate(finite("lat"), finite("lng")) ?: return null
    val icon = definition["icon"]
    return PrototypeMapMarker(
      id = field("id"),
      coordinate = point,
      title = field("title"),
      icon = (icon as? JsonPrimitive)?.takeIf { it.isString }?.content,
      asset =
        (icon as? JsonObject)
          ?.let { PrototypeMapJson.text(it["asset"]) }
          ?.let(binding::interpolate)
          ?.takeIf { it.isNotEmpty() },
      heading = finite("heading") ?: 0.0,
      animateMs = PrototypeMapJson.number(definition["animateMs"])?.toInt() ?: 0,
      row = PrototypeMapJson.scalars(row),
      index = index,
      alias = alias,
    )
  }

  private fun routes(node: PrototypeMapNode, data: JsonObject?): List<PrototypeMapRoute> {
    var total = 0
    return node.polylines.orEmpty().mapNotNull { definition ->
      val path = PrototypeMapJson.text(definition["path"]) ?: return@mapNotNull null
      val points =
        PrototypeMapJson.rows(path, data).mapNotNull {
          (it as? JsonObject)?.let(PrototypeMapJson::coordinate)
        }
      total += points.size
      if (total > MAX_POINTS) {
        throw PrototypeMapLimitException("Map polyline point limit exceeded ($MAX_POINTS)")
      }
      PrototypeMapRoute(
        points = points,
        width = PrototypeMapJson.number(definition["width"]) ?: 4.0,
        color =
          definition["color"]?.let {
            runCatching { Json.decodeFromJsonElement(PrototypeModeValue.serializer(), it) }
              .getOrNull()
          },
      )
    }
  }
}

/** Framing and zoom arithmetic of a map, with no Android in it. */
internal object PrototypeMapGeometry {
  /** The smallest span, in degrees, a fit frames: one marker must not zoom to the pole. */
  const val MIN_FIT_SPAN = 0.002

  private const val MAX_MERCATOR_LAT = 85.05112878

  /** The framing box of [points] with a 32 dp padding, or null for no points. */
  fun bounds(points: List<PrototypeMapCoordinate>): PrototypeMapBounds? {
    if (points.isEmpty()) return null
    val (west, east) = shortestArc(points.map { it.lng }.sorted())
    return PrototypeMapBounds(
      south = points.minOf { it.lat },
      north = points.maxOf { it.lat },
      west = west,
      east = east,
      padding = PrototypeMap.FIT_PADDING_DP,
    )
  }

  /**
   * The shortest arc holding every longitude of an ascending, non-empty list: the circle less the
   * widest gap between neighbors. 179 and -179 span 2 degrees (179 to 181), not 358.
   */
  private fun shortestArc(sorted: List<Double>): Pair<Double, Double> {
    var arc = sorted.first() to sorted.last()
    var widest = arc.first + 360 - arc.second
    for ((left, right) in sorted.zipWithNext()) {
      if (right - left > widest) {
        widest = right - left
        arc = right to left + 360
      }
    }
    return arc
  }

  /**
   * [points] with each longitude moved by whole turns to the copy nearest the point before it, so a
   * line over the antimeridian is drawn across it and not around the world.
   */
  fun continuous(points: List<PrototypeMapCoordinate>): List<PrototypeMapCoordinate> {
    var previous = points.firstOrNull()?.lng ?: return points
    return points.map { point ->
      previous = point.lng + 360 * round((previous - point.lng) / 360)
      point.copy(lng = previous)
    }
  }

  /** The point [fraction] of the way from [from] to [to], the short way round. */
  fun between(
    from: PrototypeMapCoordinate,
    to: PrototypeMapCoordinate,
    fraction: Double,
  ): PrototypeMapCoordinate {
    if (fraction >= 1.0) return to
    val lng = from.lng + shortestTurn(from.lng, to.lng) * fraction
    return PrototypeMapCoordinate(from.lat + (to.lat - from.lat) * fraction, wrapped(lng))
  }

  /** The signed degrees from [from] to [to], at most half a turn. */
  private fun shortestTurn(from: Double, to: Double): Double {
    val turn = (to - from).mod(360.0)
    return if (turn > 180) turn - 360 else turn
  }

  /** [lng] as the same meridian in -180..180. */
  private fun wrapped(lng: Double): Double =
    if (lng in -180.0..180.0) lng else (lng + 180).mod(360.0) - 180

  /** [bounds] widened to at least [MIN_FIT_SPAN] on each axis, centered where it was. */
  fun framed(bounds: PrototypeMapBounds): PrototypeMapBounds {
    val (south, north) = widen(bounds.south, bounds.north)
    val (west, east) = widen(bounds.west, bounds.east)
    return bounds.copy(
      south = south.coerceAtLeast(-MAX_MERCATOR_LAT),
      north = north.coerceAtMost(MAX_MERCATOR_LAT),
      west = west,
      east = east,
    )
  }

  private fun widen(low: Double, high: Double): Pair<Double, Double> {
    if (high - low >= MIN_FIT_SPAN) return low to high
    val middle = (low + high) / 2
    return (middle - MIN_FIT_SPAN / 2) to (middle + MIN_FIT_SPAN / 2)
  }

  /**
   * MapLibre counts zoom over 512-point tiles and the contract over 256-point ones (the iOS
   * renderer's altitude formula), so the same contract zoom is one MapLibre level lower.
   */
  fun nativeZoom(zoom: Double): Double = (zoom - 1.0).coerceIn(0.0, 22.0)

  /** The contract zoom a map told to show [zoom] reads back: MapLibre has nothing below 1. */
  fun drawnZoom(zoom: Double): Double = contractZoom(nativeZoom(zoom))

  /** The contract zoom a MapLibre zoom level reads as; the inverse of [nativeZoom]. */
  fun contractZoom(nativeZoom: Double): Double = (nativeZoom + 1.0).coerceIn(0.0, 22.0)
}

/** What the map writes at idle: `onCameraIdle.into` set to the camera. */
internal fun prototypeMapCameraWrite(into: String, camera: PrototypeMapCamera): PrototypeAction =
  PrototypeSetDataAction(path = into, value = JsonObject(mapOf("value" to camera.value)))

/** What a marker tap runs: the node's actions bound to the row, every `emit` naming the marker. */
internal object PrototypeMapTap {
  /**
   * The actions a marker tap runs: the node's `onMarkerTap` bound to the marker's data row, with
   * every `emit` stamped by [stamp] so its context names the tapped marker.
   */
  fun markerActions(
    actions: List<PrototypeAction>,
    marker: PrototypeMapMarker,
  ): List<PrototypeAction> =
    stamp(PrototypeRowBinding(marker.alias, marker.row, marker.index).actions(actions), marker.id)

  /**
   * Every `emit` in [actions], nested ones included (`actions`, `onSuccess`, `onError`), gets the
   * runtime-added `markerId` context entry, so a callback that runs later still names its marker.
   * The one place a real tap and a simulated `map.markerTap` fill that field.
   */
  fun stamp(actions: List<PrototypeAction>, markerId: String): List<PrototypeAction> = actions.map {
    stamp(it, markerId)
  }

  private fun stamp(action: PrototypeAction, markerId: String): PrototypeAction =
    when (action) {
      is PrototypeEmitAction ->
        action.copy(
          context =
            action.context.orEmpty().filterKeys { it != PrototypeMap.MARKER_ID } +
              (PrototypeMap.MARKER_ID to JsonObject(mapOf("value" to JsonPrimitive(markerId)))),
        )
      is PrototypeRequestAction ->
        action.copy(
          onSuccess = action.onSuccess?.let { stamp(it, markerId) },
          onError = action.onError?.let { stamp(it, markerId) },
        )
      is PrototypePlatformAction ->
        action.copy(
          onSuccess = action.onSuccess?.let { stamp(it, markerId) },
          onError = action.onError?.let { stamp(it, markerId) },
        )
      is PrototypeStartTimerAction -> action.copy(actions = stamp(action.actions, markerId))
      else -> action
    }
}

/** Reading a map's JSON: numbers that are numbers, text that is text, coordinates on the globe. */
internal object PrototypeMapJson {
  fun rows(pointer: String, data: JsonObject?): List<JsonElement> =
    (PrototypeDataPointer.resolve(data, pointer) as? JsonArray).orEmpty()

  fun coordinate(fields: JsonObject): PrototypeMapCoordinate? =
    coordinate(number(fields["lat"]), number(fields["lng"]))

  fun coordinate(lat: Double?, lng: Double?): PrototypeMapCoordinate? {
    if (lat == null || lng == null) return null
    return if (lat in -90.0..90.0 && lng in -180.0..180.0) PrototypeMapCoordinate(lat, lng)
    else null
  }

  fun number(value: JsonElement?): Double? =
    (value as? JsonPrimitive)?.takeUnless { it.isString }?.doubleOrNull?.takeIf { it.isFinite() }

  /** [key]'s number inside [range], 0 when absent, null when present and not valid. */
  fun optionalNumber(
    fields: JsonObject,
    key: String,
    range: ClosedFloatingPointRange<Double>,
  ): Double? = if (key !in fields) 0.0 else number(fields[key])?.takeIf { it in range }

  fun text(value: JsonElement?): String? =
    (value as? JsonPrimitive)?.takeIf { it.isString }?.content

  fun scalars(row: JsonObject): Map<String, PrototypeScalar> =
    row.entries.mapNotNull { (key, value) -> scalar(value)?.let { key to it } }.toMap()

  fun binding(alias: String, row: JsonObject, index: Int) =
    PrototypeRowBinding(alias, scalars(row), index, row)

  private fun scalar(value: JsonElement): PrototypeScalar? {
    val primitive = value as? JsonPrimitive ?: return null
    val flag = primitive.booleanOrNull
    return when {
      primitive.isString -> PrototypeScalar.Text(primitive.content)
      flag != null -> PrototypeScalar.BooleanValue(flag)
      else -> number(primitive)?.let { PrototypeScalar.Numeric(it) }
    }
  }
}

/** A data limit a map crossed: the node reads "Map unavailable: <message>", as on iOS. */
internal class PrototypeMapLimitException(message: String) : RuntimeException(message)
