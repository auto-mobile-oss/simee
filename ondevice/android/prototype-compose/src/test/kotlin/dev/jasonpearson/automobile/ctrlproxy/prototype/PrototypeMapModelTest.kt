package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeEmitAction
import dev.jasonpearson.automobile.protocol.PrototypeMapNode
import dev.jasonpearson.automobile.protocol.PrototypePlatformAction
import dev.jasonpearson.automobile.protocol.PrototypeRequestAction
import dev.jasonpearson.automobile.protocol.PrototypeSetStateAction
import dev.jasonpearson.automobile.protocol.PrototypeScalar
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonArray
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.put
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The `map` node's camera, markers, fit and tap actions, the twin of the iOS `PrototypeMapModel`. */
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
            add(buildJsonObject { put("lat", 37.7749); put("lng", -122.4194) })
            add(buildJsonObject { put("lat", 37.78); put("lng", -122.41) })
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
    assertEquals(PrototypeMapCamera(PrototypeMapCoordinate(37.7749, -122.4194), 13.0, 0.0, 0.0), model.camera)
    fun camera(text: String) =
      PrototypeMap.camera(Json.parseToJsonElement(text).jsonObject, null)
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

  @Test
  fun `one marker fits to a span of at least 0_002 degrees centred on it`() {
    val framed = PrototypeMapGeometry.framed(PrototypeMapGeometry.bounds(listOf(PrototypeMapCoordinate(10.0, 20.0)))!!)
    assertEquals(0.002, framed.north - framed.south, 1e-9)
    assertEquals(0.002, framed.east - framed.west, 1e-9)
    assertEquals(10.0, (framed.north + framed.south) / 2, 1e-9)
    assertEquals(20.0, (framed.east + framed.west) / 2, 1e-9)
    val wide = PrototypeMapBounds(1.0, 2.0, 3.0, 4.0, 32.0)
    assertEquals(wide, PrototypeMapGeometry.framed(wide))
  }

  @Test
  fun `a fit near a pole stays inside Web Mercator`() {
    val framed = PrototypeMapGeometry.framed(PrototypeMapGeometry.bounds(listOf(PrototypeMapCoordinate(90.0, 0.0)))!!)
    assertTrue(framed.north <= 85.05112878)
  }

  @Test
  fun `the contract zoom is one level above MapLibre's and the two convert back`() {
    assertEquals(12.0, PrototypeMapGeometry.nativeZoom(13.0), 0.0)
    assertEquals(0.0, PrototypeMapGeometry.nativeZoom(0.5), 0.0)
    assertEquals(13.0, PrototypeMapGeometry.contractZoom(PrototypeMapGeometry.nativeZoom(13.0)), 0.0)
    val span = PrototypeMapGeometry.longitudeSpan(13.0, 360.0)
    assertEquals(13.0, PrototypeMapGeometry.zoom(span, 360.0), 1e-9)
    assertEquals(0.0, PrototypeMapGeometry.zoom(0.0, 360.0), 0.0)
  }

  @Test
  fun `streets asks for a tile source this host cannot fetch and plain does not`() {
    assertTrue(PrototypeMap.style("streets").offlineChip)
    assertFalse(PrototypeMap.style("plain").offlineChip)
    assertFalse(PrototypeMap.style(null).offlineChip)
  }

  @Test
  fun `the camera rounds to its write-back precision`() {
    val rounded = PrototypeMapCamera(PrototypeMapCoordinate(1.23456789, -2.3456789), 3.14159, 10.06, 20.04).rounded
    assertEquals(PrototypeMapCamera(PrototypeMapCoordinate(1.234568, -2.345679), 3.14, 10.1, 20.0), rounded)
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
  fun `a nested emit in a callback or a timer still names the marker`() {
    val emit = PrototypeEmitAction("done")
    val request =
      PrototypeRequestAction(url = "https://example.test/x", into = "/data/x", onSuccess = listOf(emit), onError = listOf(emit))
    val stamped = PrototypeMapTap.stamp(listOf(request), "d9").single() as PrototypeRequestAction
    for (nested in stamped.onSuccess.orEmpty() + stamped.onError.orEmpty()) {
      assertEquals(JsonPrimitive("d9"), (nested as PrototypeEmitAction).context!!.getValue("markerId")["value"])
    }
    val platform = PrototypePlatformAction(call = "haptics.impact", onSuccess = listOf(emit))
    val stampedPlatform = PrototypeMapTap.stamp(listOf(platform), "d9").single() as PrototypePlatformAction
    assertEquals(
      JsonPrimitive("d9"),
      (stampedPlatform.onSuccess!!.single() as PrototypeEmitAction).context!!.getValue("markerId")["value"],
    )
  }

  @Test
  fun `an authored markerId is replaced rather than trusted`() {
    val authored = PrototypeEmitAction("x", context = mapOf("markerId" to JsonObject(mapOf("value" to JsonPrimitive("forged")))))
    val stamped = PrototypeMapTap.stamp(listOf(authored), "real").single() as PrototypeEmitAction
    assertEquals(JsonPrimitive("real"), stamped.context!!.getValue("markerId")["value"])
    assertEquals(1, stamped.context!!.size)
  }
}
