package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeEmitAction
import dev.jasonpearson.automobile.protocol.PrototypeMapNode
import dev.jasonpearson.automobile.protocol.PrototypeNode
import dev.jasonpearson.automobile.protocol.PrototypePlatformAction
import dev.jasonpearson.automobile.protocol.PrototypeRequestAction
import dev.jasonpearson.automobile.protocol.PrototypeScalar
import dev.jasonpearson.automobile.protocol.PrototypeSetDataAction
import dev.jasonpearson.automobile.protocol.PrototypeSetStateAction
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * The `map` node's camera, markers, fit and tap actions, the twin of the iOS `PrototypeMapModel`.
 */
class PrototypeMapModelTest {
  private fun data(vararg drivers: Triple<String, Double, Double>): JsonObject = buildJsonObject {
    put(
      "camera",
      buildJsonObject {
        put("lat", 37.7749)
        put("lng", -122.4194)
        put("zoom", 13)
      },
    )
    put(
      "drivers",
      buildJsonArray {
        drivers.forEach { (id, lat, lng) ->
          add(
            buildJsonObject {
              put("id", id)
              put("name", "Driver $id")
              put("lat", lat)
              put("lng", lng)
              put("heading", 90)
            },
          )
        }
      },
    )
    put(
      "route",
      buildJsonObject {
        put(
          "points",
          buildJsonArray {
            add(
              buildJsonObject {
                put("lat", 37.7749)
                put("lng", -122.4194)
              },
            )
            add(
              buildJsonObject {
                put("lat", 37.78)
                put("lng", -122.41)
              },
            )
          },
        )
      },
    )
  }

  private fun node(
    fit: String = "markers",
    markers: String =
      """{"path":"/drivers","as":"driver","id":"{driver.id}","lat":"{driver.lat}","lng":"{driver.lng}","title":"{driver.name}","heading":"{driver.heading}","animateMs":500}""",
    extra: String = "",
  ): PrototypeMapNode =
    Json.decodeFromString(
      PrototypeMapNode.serializer(),
      """{"id":"rideMap","camera":{"data":"/camera"},"fit":"$fit","markers":$markers,
        "polylines":[{"path":"/route/points","width":6}]$extra}""",
    )

  private val two = arrayOf(Triple("d1", 37.776, -122.417), Triple("d2", 37.771, -122.425))

  @Test
  fun `a marker is read from its row with its identity title heading and animation`() {
    val model = PrototypeMap.model(node(), data(*two))
    assertNull(model.error)
    assertEquals(listOf("d1", "d2"), model.markers.map { it.id })
    val first = model.markers.first()
    assertEquals(PrototypeMapCoordinate(37.776, -122.417), first.coordinate)
    assertEquals("Driver d1", first.title)
    assertEquals(90.0, first.heading, 0.0)
    assertEquals(500, first.animateMs)
    assertEquals("Map, 2 markers, 1 route", model.summary)
  }

  @Test
  fun `the camera is read inline or from data and refused outside its ranges`() {
    val model = PrototypeMap.model(node(), data(*two))
    assertEquals(
      PrototypeMapCamera(PrototypeMapCoordinate(37.7749, -122.4194), 13.0, 0.0, 0.0),
      model.camera,
    )
    fun camera(text: String) = PrototypeMap.camera(Json.parseToJsonElement(text).jsonObject, null)
    assertNotNull(camera("""{"lat":1,"lng":2,"zoom":22,"bearing":360,"tilt":60}"""))
    assertNull(camera("""{"lat":1,"lng":2,"zoom":23}"""))
    assertNull(camera("""{"lat":91,"lng":2,"zoom":3}"""))
    assertNull(camera("""{"lat":1,"lng":181,"zoom":3}"""))
    assertNull(camera("""{"lat":1,"lng":2,"zoom":3,"tilt":61}"""))
    assertNull(camera("""{"lat":1,"lng":2,"zoom":3,"bearing":"north"}"""))
  }

  @Test
  fun `a row without a usable coordinate draws no marker`() {
    val rows = data(Triple("ok", 1.0, 2.0), Triple("bad", 95.0, 2.0), Triple("worse", 1.0, 200.0))
    assertEquals(listOf("ok"), PrototypeMap.model(node(), rows).markers.map { it.id })
  }

  @Test
  fun `two rows with one marker id make the map unavailable`() {
    val model = PrototypeMap.model(node(), data(Triple("d", 1.0, 2.0), Triple("d", 3.0, 4.0)))
    assertEquals("Duplicate marker id \"d\"", model.error)
    assertTrue(model.markers.isEmpty())
  }

  @Test
  fun `501 markers make the map unavailable and 500 draw`() {
    fun rows(count: Int) = data(*Array(count) { Triple("m$it", 1.0 + it / 1000.0, 2.0) })
    assertNull(PrototypeMap.model(node(), rows(500)).error)
    assertEquals("Map marker limit exceeded (500)", PrototypeMap.model(node(), rows(501)).error)
  }

  @Test
  fun `fit markers frames the markers with 32 dp of padding and fit none frames nothing`() {
    val bounds = PrototypeMap.model(node("markers"), data(*two)).bounds
    assertEquals(PrototypeMapBounds(37.771, 37.776, -122.425, -122.417, 32.0), bounds)
    assertNull(PrototypeMap.model(node("none"), data(*two)).bounds)
    assertNull(PrototypeMap.model(node("markers"), data()).bounds)
  }

  @Test
  fun `fit route frames the polyline points`() {
    val bounds = PrototypeMap.model(node("route"), data(*two)).bounds
    assertEquals(PrototypeMapBounds(37.7749, 37.78, -122.4194, -122.41, 32.0), bounds)
  }

  private fun arc(vararg longitudes: Double): Pair<Double, Double> {
    val points = longitudes.map { PrototypeMapCoordinate(10.0, it) }
    return checkNotNull(PrototypeMapGeometry.bounds(points)).let { it.west to it.east }
  }

  @Test
  fun `points on both sides of the antimeridian fit the short arc`() {
    assertEquals(179.0 to 181.0, arc(179.0, -179.0))
    assertEquals(179.0 to 181.0, arc(-179.0, 179.0))
    assertEquals(179.0 to 181.0, arc(-179.0, 180.0, 179.0))
    // Fiji and Samoa, with New Zealand west of both.
    val (west, east) = arc(178.4, -171.8, 174.8)
    assertEquals(174.8, west, 0.0)
    assertEquals(188.2, east, 1e-9)
  }

  @Test
  fun `points that do not cross keep their minimum and maximum`() {
    assertEquals(-122.5 to -122.4, arc(-122.4, -122.5))
    assertEquals(5.0 to 5.0, arc(5.0))
    assertEquals(-60.0 to 60.0, arc(-60.0, 60.0))
    // Evenly spread points have no shorter arc.
    assertEquals(-120.0 to 120.0, arc(-120.0, 0.0, 120.0))
    assertNull(PrototypeMapGeometry.bounds(emptyList()))
  }

  @Test
  fun `a route over the antimeridian runs on past 180 and any other is untouched`() {
    fun line(vararg lng: Double) =
      PrototypeMapGeometry.continuous(lng.map { PrototypeMapCoordinate(1.0, it) }).map { it.lng }
    assertEquals(listOf(179.0, 181.0, 179.5), line(179.0, -179.0, 179.5))
    assertEquals(listOf(-179.0, -181.0), line(-179.0, 179.0))
    assertEquals(listOf(-122.4194, -122.41, 37.5), line(-122.4194, -122.41, 37.5))
    assertTrue(PrototypeMapGeometry.continuous(emptyList()).isEmpty())
  }

  @Test
  fun `a marker glides the short way and ends exactly on its coordinate`() {
    val from = PrototypeMapCoordinate(0.0, 179.0)
    val to = PrototypeMapCoordinate(2.0, -179.0)
    assertEquals(from, PrototypeMapGeometry.between(from, to, 0.0))
    assertEquals(
      PrototypeMapCoordinate(1.5, -179.5),
      PrototypeMapGeometry.between(from, to, 0.75),
    )
    assertEquals(to, PrototypeMapGeometry.between(from, to, 1.0))
  }

  @Test
  fun `one marker fits to a span of at least 0_002 degrees centered on it`() {
    val framed =
      PrototypeMapGeometry.framed(
        PrototypeMapGeometry.bounds(listOf(PrototypeMapCoordinate(10.0, 20.0)))!!,
      )
    assertEquals(0.002, framed.north - framed.south, 1e-9)
    assertEquals(0.002, framed.east - framed.west, 1e-9)
    assertEquals(10.0, (framed.north + framed.south) / 2, 1e-9)
    assertEquals(20.0, (framed.east + framed.west) / 2, 1e-9)
    val wide = PrototypeMapBounds(1.0, 2.0, 3.0, 4.0, 32.0)
    assertEquals(wide, PrototypeMapGeometry.framed(wide))
  }

  @Test
  fun `a fit near a pole stays inside Web Mercator`() {
    val framed =
      PrototypeMapGeometry.framed(
        PrototypeMapGeometry.bounds(listOf(PrototypeMapCoordinate(90.0, 0.0)))!!,
      )
    assertTrue(framed.north <= 85.05112878)
  }

  @Test
  fun `the contract zoom is one level above MapLibre's and the two convert back`() {
    assertEquals(12.0, PrototypeMapGeometry.nativeZoom(13.0), 0.0)
    assertEquals(0.0, PrototypeMapGeometry.nativeZoom(0.5), 0.0)
    assertEquals(
      13.0,
      PrototypeMapGeometry.contractZoom(PrototypeMapGeometry.nativeZoom(13.0)),
      0.0,
    )
    assertEquals(1.0, PrototypeMapGeometry.drawnZoom(0.5), 0.0)
    assertEquals(22.0, PrototypeMapGeometry.drawnZoom(22.0), 0.0)
  }

  @Test
  fun `streets asks for a tile source this host cannot fetch and plain does not`() {
    assertTrue(PrototypeMap.style("streets").offlineChip)
    assertFalse(PrototypeMap.style("plain").offlineChip)
    assertFalse(PrototypeMap.style(null).offlineChip)
  }

  @Test
  fun `the camera rounds to its write-back precision`() {
    val rounded =
      PrototypeMapCamera(PrototypeMapCoordinate(1.23456789, -2.3456789), 3.14159, 10.06, 20.04)
        .rounded
    assertEquals(
      PrototypeMapCamera(PrototypeMapCoordinate(1.234568, -2.345679), 3.14, 10.1, 20.0),
      rounded,
    )
  }

  @Test
  fun `rounding goes away from zero and has no minus zero or bearing of 360`() {
    val center = PrototypeMapCoordinate(-0.0000005, -0.0000001)
    val rounded = PrototypeMapCamera(center, 2.005, 359.97, 0.0).rounded
    assertEquals(PrototypeMapCoordinate(-0.000001, 0.0), rounded.center)
    assertEquals(0.0, rounded.bearing, 0.0)
  }

  @Test
  fun `the camera is written with every field a camera has`() {
    val camera = PrototypeMapCamera(PrototypeMapCoordinate(1.5, -2.5), 3.25, 10.0, 20.0)
    val action = prototypeMapCameraWrite("/data/last", camera) as PrototypeSetDataAction
    assertEquals("/data/last", action.path)
    val written = action.value.getValue("value").jsonObject
    assertEquals(setOf("lat", "lng", "zoom", "bearing", "tilt"), written.keys)
    assertEquals(camera, PrototypeMap.camera(written, null))
  }

  @Test
  fun `a marker asset or icon comes from the icon field`() {
    val asset =
      node(
        markers =
          """{"path":"/drivers","as":"driver","id":"{driver.id}","lat":"{driver.lat}","lng":"{driver.lng}","title":"{driver.name}","icon":{"asset":"car-{driver.id}"}}""",
      )
    assertEquals("car-d1", PrototypeMap.model(asset, data(*two)).markers.first().asset)
    val icon =
      node(
        markers =
          """{"path":"/drivers","as":"driver","id":"{driver.id}","lat":"{driver.lat}","lng":"{driver.lng}","title":"{driver.name}","icon":"directions_car"}""",
      )
    val marker = PrototypeMap.model(icon, data(*two)).markers.first()
    assertEquals("directions_car", marker.icon)
    assertNull(marker.asset)
  }

  @Test
  fun `a tap runs onMarkerTap bound to the marker row and every emit names the marker`() {
    val actions =
      Json.decodeFromString(
          PrototypeMapNode.serializer(),
          """{"id":"m","onMarkerTap":[
            {"type":"setState","key":"picked","value":"{driver.id}"},
            {"type":"emit","name":"picked","context":{"who":{"value":"x"}}}]}""",
        )
        .onMarkerTap!!
    val marker = PrototypeMap.model(node(), data(*two)).markers.last()
    val bound = PrototypeMapTap.markerActions(actions, marker)
    assertEquals(PrototypeSetStateAction("picked", PrototypeScalar.Text("d2")), bound[0])
    val emit = bound[1] as PrototypeEmitAction
    assertEquals(setOf("who", "markerId"), emit.context!!.keys)
    assertEquals(JsonPrimitive("d2"), emit.context!!.getValue("markerId")["value"])
  }

  @Test
  fun `a literal in an emit context takes the marker row's fields and keeps their type`() {
    val emit =
      PrototypeEmitAction(
        "picked",
        context =
          mapOf(
            "driver" to JsonObject(mapOf("value" to JsonPrimitive("{driver.name}"))),
            "heading" to JsonObject(mapOf("value" to JsonPrimitive("{driver.heading}"))),
          ),
      )
    val marker = PrototypeMap.model(node(), data(*two)).markers.last()
    val bound = PrototypeMapTap.markerActions(listOf(emit), marker).single() as PrototypeEmitAction
    val context = checkNotNull(bound.context)
    assertEquals(JsonPrimitive("Driver d2"), context.getValue("driver")["value"])
    assertFalse(context.getValue("heading").getValue("value").jsonPrimitive.isString)
  }

  private fun repeated(markerAlias: String): List<PrototypeMapNode> {
    val column =
      Json.decodeFromString(
        PrototypeNode.serializer(),
        """{"type":"column","repeat":{"items":[{"id":"g1","drivers":"a"},{"id":"g2","drivers":"b"}],
          "as":"group","key":"id"},"children":[{"type":"map","camera":{"data":"/{group.drivers}/0"},
          "markers":{"path":"/{group.drivers}","as":"$markerAlias","id":"{$markerAlias.id}",
            "lat":"{$markerAlias.lat}","lng":"{$markerAlias.lng}","title":"{$markerAlias.name}"},
          "polylines":[{"path":"/{group.drivers}"}],
          "onMarkerTap":[{"type":"emit","name":"tapped_{group.id}","context":{
            "group":{"item":"id"},"driver":{"value":"{$markerAlias.name}"}}}]}]}""",
      )
    return prototypeChildEntries(column, "$").map { it.node as PrototypeMapNode }
  }

  private val groups =
    Json.parseToJsonElement(
        """{"a":[{"id":"d1","name":"Ana","lat":1,"lng":2,"zoom":3}],
          "b":[{"id":"d2","name":"Ben","lat":3,"lng":4,"zoom":5}]}""",
      )
      .jsonObject

  @Test
  fun `a marker tap in a repeated map binds the row and the marker`() {
    val maps = repeated("driver")
    assertEquals(2, maps.size)
    val expected = listOf(listOf("g1", "Ana", "d1"), listOf("g2", "Ben", "d2"))
    for ((map, want) in maps.zip(expected)) {
      val model = PrototypeMap.model(map, groups)
      val marker = model.markers.single()
      assertEquals(marker.coordinate, model.camera?.center)
      assertEquals(listOf(marker.coordinate), model.routes.single().points)
      val actions = PrototypeMapTap.markerActions(map.onMarkerTap.orEmpty(), marker)
      val emit = actions.single() as PrototypeEmitAction
      assertEquals("tapped_${want[0]}", emit.name)
      assertEquals(
        mapOf("group" to want[0], "driver" to want[1], "markerId" to want[2]),
        emit.context?.mapValues { it.value.getValue("value").jsonPrimitive.content },
      )
    }
  }

  @Test
  fun `a marker alias that repeats the row's name shadows it in the tap`() {
    val map = repeated("group").first()
    val marker = PrototypeMap.model(map, groups).markers.single()
    val emit =
      PrototypeMapTap.markerActions(map.onMarkerTap.orEmpty(), marker).single()
        as PrototypeEmitAction
    assertEquals("tapped_d1", emit.name)
  }

  @Test
  fun `a nested emit in a callback or a timer still names the marker`() {
    val emit = PrototypeEmitAction("done")
    val request =
      PrototypeRequestAction(
        url = "https://example.test/x",
        into = "/data/x",
        onSuccess = listOf(emit),
        onError = listOf(emit),
      )
    val stamped = PrototypeMapTap.stamp(listOf(request), "d9").single() as PrototypeRequestAction
    for (nested in stamped.onSuccess.orEmpty() + stamped.onError.orEmpty()) {
      assertEquals(
        JsonPrimitive("d9"),
        (nested as PrototypeEmitAction).context!!.getValue("markerId")["value"],
      )
    }
    val platform = PrototypePlatformAction(call = "haptics.impact", onSuccess = listOf(emit))
    val stampedPlatform =
      PrototypeMapTap.stamp(listOf(platform), "d9").single() as PrototypePlatformAction
    assertEquals(
      JsonPrimitive("d9"),
      (stampedPlatform.onSuccess!!.single() as PrototypeEmitAction)
        .context!!
        .getValue("markerId")["value"],
    )
  }

  @Test
  fun `an authored markerId is replaced rather than trusted`() {
    val authored =
      PrototypeEmitAction(
        "x",
        context = mapOf("markerId" to JsonObject(mapOf("value" to JsonPrimitive("forged")))),
      )
    val stamped = PrototypeMapTap.stamp(listOf(authored), "real").single() as PrototypeEmitAction
    assertEquals(JsonPrimitive("real"), stamped.context!!.getValue("markerId")["value"])
    assertEquals(1, stamped.context!!.size)
  }
}
