package dev.jasonpearson.automobile.prototype.map.maplibre

import android.content.Context
import android.view.View
import androidx.lifecycle.Lifecycle
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCommand
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCoordinate
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapDrawnRoute
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapLifecycle
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapPoint
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapSurface
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapZoom
import org.maplibre.android.camera.CameraPosition
import org.maplibre.android.camera.CameraUpdateFactory
import org.maplibre.android.geometry.LatLng
import org.maplibre.android.geometry.LatLngBounds
import org.maplibre.android.maps.MapLibreMap
import org.maplibre.android.maps.MapLibreMapOptions
import org.maplibre.android.maps.MapView
import org.maplibre.android.maps.Style
import org.maplibre.android.style.layers.LineLayer
import org.maplibre.android.style.layers.Property
import org.maplibre.android.style.layers.PropertyFactory
import org.maplibre.android.style.sources.GeoJsonSource
import org.maplibre.geojson.Feature
import org.maplibre.geojson.LineString
import org.maplibre.geojson.Point

/**
 * One MapLibre [MapView] for one `map` node. The map comes up asynchronously, so the camera, fit
 * and routes the renderer sends first are held and applied when it is ready; markers are Compose,
 * drawn at the points [project] gives, so this class draws only the base map and the routes.
 */
internal class MapLibreSurface(context: Context, lifecycle: Lifecycle) : PrototypeMapSurface {
  private val density = context.resources.displayMetrics.density
  private val mapView =
    MapView(
      context,
      MapLibreMapOptions.createFromAttributes(context)
        .attributionEnabled(false)
        .logoEnabled(false)
        .compassEnabled(false)
        // A texture view composes with the Compose markers over it and clips with its host.
        .textureMode(true),
    )
  private val lifecycleBridge = PrototypeMapLifecycle(MapViewTarget(mapView))
  private val onLayout = View.OnLayoutChangeListener { _, _, _, _, _, _, _, _, _ -> moved() }

  private var map: MapLibreMap? = null
  private var styleLoaded = false
  private var released = false
  private var listener: (() -> Unit)? = null
  private var pendingMove: PrototypeMapCommand.MoveTo? = null
  private var pendingFit: PrototypeMapCommand.Fit? = null
  private var routes: List<PrototypeMapDrawnRoute> = emptyList()
  private var drawnRoutes = 0

  override val view: View
    get() = mapView

  init {
    mapView.onCreate(null)
    mapView.addOnLayoutChangeListener(onLayout)
    mapView.getMapAsync { ready -> if (!released) attach(ready) }
    lifecycleBridge.follow(lifecycle)
  }

  private fun attach(ready: MapLibreMap) {
    map = ready
    ready.uiSettings.isCompassEnabled = false
    ready.addOnCameraMoveListener { moved() }
    ready.addOnCameraIdleListener { moved() }
    ready.setStyle(Style.Builder().fromJson(PlainMapStyle.json)) {
      if (released) return@setStyle
      styleLoaded = true
      drawRoutes()
      moved()
    }
    pendingMove?.let(::move)
    pendingFit?.let(::fit)
    pendingMove = null
    pendingFit = null
  }

  override fun apply(command: PrototypeMapCommand) {
    if (released) return
    when (command) {
      is PrototypeMapCommand.MoveTo -> if (map == null) pendingMove = command else move(command)
      is PrototypeMapCommand.Fit -> if (map == null) pendingFit = command else fit(command)
    }
  }

  private fun move(command: PrototypeMapCommand.MoveTo) {
    val camera = command.camera
    val position =
      CameraPosition.Builder()
        .target(LatLng(camera.center.lat, camera.center.lng))
        .zoom(PrototypeMapZoom.toNative(camera.zoom))
        .bearing(camera.bearing)
        .tilt(camera.tilt)
        .build()
    map?.moveCamera(CameraUpdateFactory.newCameraPosition(position))
  }

  private fun fit(command: PrototypeMapCommand.Fit) {
    val bounds = command.bounds
    // Fitting needs a size; the renderer plans a fit only once the view has one.
    if (mapView.width == 0 || mapView.height == 0) return
    val box = LatLngBounds.from(bounds.north, bounds.east, bounds.south, bounds.west)
    map?.moveCamera(
      CameraUpdateFactory.newLatLngBounds(box, (bounds.padding * density).toInt()),
    )
  }

  override fun setRoutes(routes: List<PrototypeMapDrawnRoute>) {
    if (released || routes == this.routes) return
    this.routes = routes
    if (styleLoaded) drawRoutes()
  }

  private fun drawRoutes() {
    val style = map?.style ?: return
    repeat(drawnRoutes) { index ->
      style.removeLayer("$ROUTE_LAYER$index")
      style.removeSource("$ROUTE_SOURCE$index")
    }
    drawnRoutes = 0
    routes.forEachIndexed { index, route ->
      if (route.points.size < 2) return@forEachIndexed
      val line = LineString.fromLngLats(route.points.map { Point.fromLngLat(it.lng, it.lat) })
      style.addSource(GeoJsonSource("$ROUTE_SOURCE$index", Feature.fromGeometry(line)))
      style.addLayer(
        LineLayer("$ROUTE_LAYER$index", "$ROUTE_SOURCE$index")
          .withProperties(
            PropertyFactory.lineColor(route.argb),
            PropertyFactory.lineWidth(route.widthDp.toFloat()),
            PropertyFactory.lineCap(Property.LINE_CAP_ROUND),
            PropertyFactory.lineJoin(Property.LINE_JOIN_ROUND),
          ),
      )
      drawnRoutes = index + 1
    }
  }

  override fun project(coordinate: PrototypeMapCoordinate): PrototypeMapPoint? {
    val ready = map?.takeIf { styleLoaded && mapView.width > 0 && mapView.height > 0 } ?: return null
    val point = ready.projection.toScreenLocation(LatLng(coordinate.lat, coordinate.lng))
    return PrototypeMapPoint(point.x, point.y)
  }

  override fun setOnCameraMoved(listener: (() -> Unit)?) {
    this.listener = listener
  }

  private fun moved() {
    if (!released) listener?.invoke()
  }

  override fun release() {
    if (released) return
    released = true
    listener = null
    mapView.removeOnLayoutChangeListener(onLayout)
    lifecycleBridge.release()
    map = null
  }

  private companion object {
    const val ROUTE_SOURCE = "simee-route-source-"
    const val ROUTE_LAYER = "simee-route-layer-"
  }
}

/** A [MapView] in the lifecycle order [PrototypeMapLifecycle] keeps. */
private class MapViewTarget(private val mapView: MapView) : PrototypeMapLifecycle.Target {
  override fun onStart() = mapView.onStart()

  override fun onResume() = mapView.onResume()

  override fun onPause() = mapView.onPause()

  override fun onStop() = mapView.onStop()

  override fun onDestroy() = mapView.onDestroy()
}
