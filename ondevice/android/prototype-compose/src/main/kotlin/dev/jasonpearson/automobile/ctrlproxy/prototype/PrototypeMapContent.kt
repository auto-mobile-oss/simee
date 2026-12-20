package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.animation.core.animateFloatAsState
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.clickable
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.height
import androidx.compose.foundation.layout.offset
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.size
import androidx.compose.foundation.layout.width
import androidx.compose.foundation.shape.CircleShape
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.automirrored.filled.HelpOutline
import androidx.compose.material.icons.filled.Place
import androidx.compose.material3.Icon
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Surface
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableIntStateOf
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.toArgb
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.platform.LocalContext
import androidx.compose.ui.platform.LocalDensity
import androidx.compose.ui.semantics.Role
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.role
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.text.style.TextOverflow
import androidx.compose.ui.unit.Density
import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.dp
import androidx.compose.ui.unit.sp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.lifecycle.compose.LocalLifecycleOwner
import dev.jasonpearson.automobile.protocol.PrototypeMapNode
import kotlin.math.roundToInt

/** The height a map without an authored one takes, as on iOS (`idealHeight: 360`). */
private val DEFAULT_MAP_HEIGHT = 360.dp

private val MARKER_WIDTH = 120.dp
private val MARKER_ICON = 28.dp

/** The icon's centre sits this far below the top of the marker box; the title hangs below it. */
private val MARKER_ICON_CENTER = 18.dp

/**
 * A `map` node (#4098): the host's [PrototypeMapEngine] draws the base map, the camera and the
 * routes, and Compose draws each marker over it from the engine's projection, so every marker is
 * a real accessibility node with its title as its label and a tap that runs the node's
 * `onMarkerTap`. A host that registers no [PrototypeMapModule] draws nothing: such a host refuses
 * the spec before it gets here.
 */
@Composable
internal fun RenderPrototypeMap(
  rendered: PrototypeRenderNode,
  modifier: Modifier,
  interact: (PrototypeInteraction) -> Unit,
) {
  val node = rendered.source as? PrototypeMapNode ?: return
  val model = rendered.map ?: return
  val module =
    LocalPrototypeStackRuntime.current
      ?.platformRegistry
      ?.modules
      ?.filterIsInstance<PrototypeMapModule>()
      ?.firstOrNull()
  val sized = if (node.style?.height == null) modifier.height(DEFAULT_MAP_HEIGHT) else modifier
  if (module == null) {
    Box(sized)
    return
  }
  if (model.error != null) {
    Box(sized, Alignment.Center) {
      Text("Map unavailable: ${model.error}", style = MaterialTheme.typography.bodySmall)
    }
    return
  }
  PrototypeMapBody(rendered, model, module, sized, interact)
}

@Composable
private fun PrototypeMapBody(
  rendered: PrototypeRenderNode,
  model: PrototypeMapModel,
  module: PrototypeMapModule,
  modifier: Modifier,
  interact: (PrototypeInteraction) -> Unit,
) {
  val node = rendered.source as PrototypeMapNode
  val style = remember(node.mapStyle) { PrototypeMap.style(node.mapStyle) }
  val surface = rememberPrototypeMapSurface(module, rendered.identity, style)
  var size by remember(surface) { mutableStateOf(IntSize.Zero) }
  var moved by remember(surface) { mutableIntStateOf(0) }
  DisposableEffect(surface) {
    surface.setOnCameraMoved { moved++ }
    onDispose { surface.setOnCameraMoved(null) }
  }
  PrototypeMapDrawing(surface, model, size)

  val host = MarkerHost(surface, moved, node.id ?: node.testTag ?: "map", LocalDensity.current)
  Box(modifier.onSizeChanged { size = it }) {
    AndroidView(factory = { surface.view }, modifier = Modifier.fillMaxSize())
    for (marker in model.markers) {
      key(marker.id) {
        PrototypeMapMarkerView(marker, host) {
          interact(
            PrototypeInteraction.Tap(PrototypeMapTap.markerActions(node.onMarkerTap.orEmpty(), marker)),
          )
        }
      }
    }
    if (style.offlineChip) OfflineChip(Modifier.align(Alignment.TopEnd))
  }
}

/**
 * One native map per node, released when the node leaves the composition: a screen change, the
 * module closing, or the activity going away on rotation, which composes a fresh one.
 */
@Composable
private fun rememberPrototypeMapSurface(
  module: PrototypeMapModule,
  identity: String,
  style: PrototypeMapStyle,
): PrototypeMapSurface {
  val context = LocalContext.current
  val lifecycle = LocalLifecycleOwner.current.lifecycle
  val surface = remember(module, identity) { module.engine.create(context, lifecycle, style) }
  DisposableEffect(surface) { onDispose { surface.release() } }
  return surface
}

/** Tells the surface the model's camera, fit and routes, once the view has a size. */
@Composable
private fun PrototypeMapDrawing(
  surface: PrototypeMapSurface,
  model: PrototypeMapModel,
  size: IntSize,
) {
  val viewport = remember(surface) { PrototypeMapViewport() }
  val fallback = MaterialTheme.colorScheme.primary
  val routes =
    model.routes.map { route ->
      PrototypeMapDrawnRoute(
        route.points,
        route.width,
        (prototypeThemedColor(null, route.color) ?: fallback).toArgb(),
      )
    }
  LaunchedEffect(surface, model.camera, model.bounds, size) {
    val hasSize = size.width > 0 && size.height > 0
    viewport.plan(model, hasSize).forEach(surface::apply)
  }
  LaunchedEffect(surface, routes) { surface.setRoutes(routes) }
}

@Composable
private fun OfflineChip(modifier: Modifier) {
  Surface(
    modifier = modifier.padding(8.dp),
    shape = CircleShape,
    color = MaterialTheme.colorScheme.surfaceVariant,
  ) {
    Text(
      "Offline map",
      modifier = Modifier.padding(horizontal = 10.dp, vertical = 4.dp),
      style = MaterialTheme.typography.labelSmall,
    )
  }
}

/** What every marker of one map shares; [tick] moves with the camera so markers re-project. */
private class MarkerHost(
  val surface: PrototypeMapSurface,
  val tick: Int,
  val nodeTag: String,
  val density: Density,
)

@Composable
private fun PrototypeMapMarkerView(marker: PrototypeMapMarker, host: MarkerHost, onTap: () -> Unit) {
  // A moved marker glides between its coordinates; a camera move re-projects without gliding.
  val glide = tween<Float>(marker.animateMs.coerceAtLeast(0))
  val lat by animateFloatAsState(marker.coordinate.lat.toFloat(), glide, label = "marker-lat")
  val lng by animateFloatAsState(marker.coordinate.lng.toFloat(), glide, label = "marker-lng")
  val at =
    if (marker.animateMs <= 0) marker.coordinate
    else PrototypeMapCoordinate(lat.toDouble(), lng.toDouble())
  val surface = host.surface
  val point = remember(host.tick, at, surface) { surface.project(at) } ?: return
  val halfWidth = with(host.density) { MARKER_WIDTH.toPx() / 2 }
  val iconCentre = with(host.density) { MARKER_ICON_CENTER.toPx() }
  Column(
    Modifier.width(MARKER_WIDTH)
      .offset { IntOffset((point.x - halfWidth).roundToInt(), (point.y - iconCentre).roundToInt()) }
      .semantics {
        contentDescription = marker.title
        role = Role.Button
        testTag = "${host.nodeTag}/marker/${marker.id}"
      }
      .clickable(onClick = onTap),
    horizontalAlignment = Alignment.CenterHorizontally,
  ) {
    PrototypeMapMarkerIcon(marker, host.density.density)
    Text(
      marker.title,
      style = MaterialTheme.typography.labelSmall.copy(fontSize = 12.sp),
      maxLines = 1,
      overflow = TextOverflow.Ellipsis,
      modifier = Modifier.padding(horizontal = 2.dp),
    )
  }
}

@Composable
private fun PrototypeMapMarkerIcon(marker: PrototypeMapMarker, density: Float) {
  val turn = Modifier.size(MARKER_ICON).rotate(marker.heading.toFloat())
  val pixels = (MARKER_ICON.value * density).roundToInt()
  val target = PrototypeImageTarget(pixels, pixels)
  val state = marker.asset?.let { rememberPrototypeImage(it, target) }
  val image = (state as? PrototypeImageState.Ready)?.image as? BitmapPrototypeImage
  when {
    image != null -> Image(rememberPrototypeImageBitmap(image, marker.asset.orEmpty()), null, turn)
    else -> {
      val vector = prototypeIcon(marker.icon)
      val fallback = if (marker.icon == null && marker.asset == null) Icons.Default.Place else null
      val glyph = vector ?: fallback ?: Icons.AutoMirrored.Filled.HelpOutline
      Icon(glyph, contentDescription = null, modifier = turn, tint = MaterialTheme.colorScheme.primary)
    }
  }
}
