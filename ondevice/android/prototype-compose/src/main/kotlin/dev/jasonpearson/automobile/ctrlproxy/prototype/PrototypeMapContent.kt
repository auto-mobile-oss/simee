package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.animation.core.Animatable
import androidx.compose.animation.core.tween
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.border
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
import androidx.compose.runtime.produceState
import androidx.compose.runtime.remember
import androidx.compose.runtime.rememberCoroutineScope
import androidx.compose.runtime.rememberUpdatedState
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.draw.rotate
import androidx.compose.ui.graphics.Color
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
import androidx.lifecycle.Lifecycle
import androidx.lifecycle.compose.LocalLifecycleOwner
import androidx.lifecycle.repeatOnLifecycle
import dev.jasonpearson.automobile.protocol.PrototypeMapNode
import kotlin.math.min
import kotlin.math.roundToInt
import kotlinx.coroutines.Job
import kotlinx.coroutines.delay
import kotlinx.coroutines.launch

/** The height a map without an authored one takes, as on iOS (`idealHeight: 360`). */
private val DEFAULT_MAP_HEIGHT = 360.dp

private val MARKER_WIDTH = 120.dp
private val MARKER_HEIGHT = 60.dp
private val MARKER_ICON = 28.dp

/** The icon's center sits this far below the top of the marker box; the title hangs below it. */
private val MARKER_ICON_CENTER = 18.dp

private val USER_DOT = 18.dp
private val USER_DOT_COLOR = Color(0xFF007AFF)

/** A finger lifting into a fling rests for a moment; only a camera still at rest is written. */
private const val IDLE_SETTLE_MS = 50L

/**
 * A `map` node (#4098): the host's [PrototypeMapEngine] draws the base map, the camera and the
 * routes, and Compose draws each marker over it from the engine's projection, so every marker is a
 * real accessibility node with its title as its label and a tap that runs the node's `onMarkerTap`.
 * A host that registers no [PrototypeMapModule] draws nothing: such a host refuses the spec before
 * it gets here.
 */
@Composable
internal fun RenderPrototypeMap(
  rendered: PrototypeRenderNode,
  modifier: Modifier,
  interact: (PrototypeInteraction) -> Unit,
) {
  val node = rendered.source as? PrototypeMapNode ?: return
  val model = rendered.map ?: return
  val modules = LocalPrototypeStackRuntime.current?.platformRegistry?.modules.orEmpty()
  val module = modules.filterIsInstance<PrototypeMapModule>().firstOrNull()
  val sized = if (node.style?.height == null) modifier.height(DEFAULT_MAP_HEIGHT) else modifier
  if (module == null) {
    Box(sized)
    return
  }
  val context = LocalContext.current
  val refused = model.error ?: remember(module) { module.engine.unavailable(context) }
  if (refused != null) {
    Box(sized, Alignment.Center) {
      Text("Map unavailable: $refused", style = MaterialTheme.typography.bodySmall)
    }
    return
  }
  // A new surface is a new view: AndroidView keeps the one it made.
  key(module, rendered.identity) {
    PrototypeMapBody(
      node,
      model,
      module,
      modules.filterIsInstance<PrototypeLocationModule>().firstOrNull(),
      sized,
      interact,
    )
  }
}

@Composable
private fun PrototypeMapBody(
  node: PrototypeMapNode,
  model: PrototypeMapModel,
  module: PrototypeMapModule,
  location: PrototypeLocationModule?,
  modifier: Modifier,
  interact: (PrototypeInteraction) -> Unit,
) {
  val style = remember(node.mapStyle) { PrototypeMap.style(node.mapStyle) }
  val surface = rememberPrototypeMapSurface(module, style)
  val viewport = remember(surface) { PrototypeMapViewport() }
  var size by remember(surface) { mutableStateOf(IntSize.Zero) }
  val tick = rememberPrototypeMapCamera(surface, viewport, node.onCameraIdle?.into, interact)
  PrototypeMapDrawing(surface, viewport, model, size)

  val host =
    MapOverlayHost(surface, tick, size, node.id ?: node.testTag ?: "map", LocalDensity.current)
  // Clipped, so a marker past the edge neither draws over nor takes a tap from what is beside it.
  Box(modifier.clipToBounds().onSizeChanged { size = it }) {
    AndroidView(factory = { surface.view }, modifier = Modifier.fillMaxSize())
    if (model.showUserLocation && location != null) PrototypeMapUserLocation(location, host)
    for (marker in model.markers) {
      key(marker.id) {
        PrototypeMapMarkerView(marker, host) {
          val actions = PrototypeMapTap.markerActions(node.onMarkerTap.orEmpty(), marker)
          interact(PrototypeInteraction.Tap(actions))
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
  style: PrototypeMapStyle,
): PrototypeMapSurface {
  val context = LocalContext.current
  val lifecycle = LocalLifecycleOwner.current.lifecycle
  val surface = remember { module.engine.create(context, lifecycle, style) }
  DisposableEffect(surface) { onDispose { surface.release() } }
  return surface
}

/**
 * Follows the surface's camera: the returned count changes when markers must be projected again,
 * and a camera someone moved is written to [into] once it rests (#4683).
 */
@Composable
private fun rememberPrototypeMapCamera(
  surface: PrototypeMapSurface,
  viewport: PrototypeMapViewport,
  into: String?,
  interact: (PrototypeInteraction) -> Unit,
): Int {
  val scope = rememberCoroutineScope()
  val target by rememberUpdatedState(into)
  val write by rememberUpdatedState(interact)
  var tick by remember(surface) { mutableIntStateOf(0) }
  DisposableEffect(surface) {
    var resting: Job? = null
    surface.setListener(
      object : PrototypeMapSurface.Listener {
        override fun onProjectionChanged() {
          tick++
        }

        override fun onCameraMoveStarted() {
          resting?.cancel()
        }

        override fun onCameraIdle(camera: PrototypeMapCamera) {
          resting?.cancel()
          resting = scope.launch {
            delay(IDLE_SETTLE_MS)
            val path = target ?: return@launch
            val rested = viewport.idle(camera) ?: return@launch
            write(PrototypeInteraction.Tap(listOf(prototypeMapCameraWrite(path, rested))))
          }
        }
      },
    )
    onDispose {
      resting?.cancel()
      surface.setListener(null)
    }
  }
  return tick
}

/** Tells the surface the model's camera, fit and routes, once the view has a size. */
@Composable
private fun PrototypeMapDrawing(
  surface: PrototypeMapSurface,
  viewport: PrototypeMapViewport,
  model: PrototypeMapModel,
  size: IntSize,
) {
  val fallback = MaterialTheme.colorScheme.primary
  val routes =
    model.routes.map { route ->
      PrototypeMapDrawnRoute(
        PrototypeMapGeometry.continuous(route.points),
        route.width,
        (prototypeThemedColor(null, route.color) ?: fallback).toArgb(),
      )
    }
  LaunchedEffect(surface, model.camera, model.bounds, size) {
    viewport.plan(model, size.width, size.height).forEach(surface::apply)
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

/** What everything drawn over one map shares; [tick] moves with the camera so it re-projects. */
private class MapOverlayHost(
  val surface: PrototypeMapSurface,
  val tick: Int,
  val size: IntSize,
  val nodeTag: String,
  val density: Density,
)

/**
 * The user's own position (#4683), read from the location module: nothing is drawn while the app
 * does not hold the permission, and nothing here asks for it. Read only in the foreground, and
 * again after each return to it, which is where a permission prompt ends.
 */
@Composable
private fun PrototypeMapUserLocation(location: PrototypeLocationModule, host: MapOverlayHost) {
  val lifecycle = LocalLifecycleOwner.current.lifecycle
  val fix by
    produceState<LocationFix?>(null, location, lifecycle) {
      lifecycle.repeatOnLifecycle(Lifecycle.State.RESUMED) {
        location.position().collect { value = it }
      }
    }
  val at = fix?.let { PrototypeMapCoordinate(it.latitude, it.longitude) } ?: return
  val point = remember(host.tick, at, host.surface) { host.surface.project(at) } ?: return
  val half = with(host.density) { USER_DOT.toPx() / 2 }
  Box(
    Modifier.offset { IntOffset((point.x - half).roundToInt(), (point.y - half).roundToInt()) }
      .size(USER_DOT)
      .background(USER_DOT_COLOR, CircleShape)
      .border(3.dp, Color.White, CircleShape)
      .semantics {
        contentDescription = "My Location"
        testTag = "${host.nodeTag}/user"
      },
  )
}

/** Where a marker is drawn now: a moved one glides from where it was, for its `animateMs`. */
@Composable
private fun rememberGlide(marker: PrototypeMapMarker): PrototypeMapCoordinate {
  val target = marker.coordinate
  var from by remember { mutableStateOf(target) }
  var to by remember { mutableStateOf(target) }
  val progress = remember { Animatable(1f) }
  LaunchedEffect(target) {
    if (target == to) return@LaunchedEffect
    val here = PrototypeMapGeometry.between(from, to, progress.value.toDouble())
    progress.snapTo(0f)
    from = here
    to = target
    progress.animateTo(1f, tween(marker.animateMs))
  }
  if (marker.animateMs <= 0) return target
  return PrototypeMapGeometry.between(from, to, progress.value.toDouble())
}

@Composable
private fun PrototypeMapMarkerView(
  marker: PrototypeMapMarker,
  host: MapOverlayHost,
  onTap: () -> Unit,
) {
  val at = rememberGlide(marker)
  val surface = host.surface
  val point = remember(host.tick, at, surface) { surface.project(at) } ?: return
  val (half, height, iconCenter) =
    with(host.density) {
      Triple(
        min(MARKER_WIDTH.toPx(), host.size.width.toFloat()) / 2,
        MARKER_HEIGHT.toPx(),
        MARKER_ICON_CENTER.toPx(),
      )
    }
  // A marker out of sight is not there to find, to read out or to tap.
  if (point.x < -half || point.x > host.size.width + half) return
  if (point.y < -height || point.y > host.size.height + height) return
  Column(
    Modifier.offset {
        IntOffset((point.x - half).roundToInt(), (point.y - iconCenter).roundToInt())
      }
      .width(MARKER_WIDTH)
      .semantics {
        contentDescription = marker.title
        role = Role.Button
        testTag = "${host.nodeTag}/marker/${marker.id}"
      }
      .clickable(onClick = onTap)
      .padding(top = MARKER_ICON_CENTER - MARKER_ICON / 2),
    horizontalAlignment = Alignment.CenterHorizontally,
  ) {
    PrototypeMapMarkerIcon(marker, host.density.density)
    // The base map is light in every theme, so the title brings its own background, as on iOS.
    if (marker.title.isNotEmpty())
      Text(
        marker.title,
        style = MaterialTheme.typography.labelSmall.copy(fontSize = 12.sp),
        color = MaterialTheme.colorScheme.onSurface,
        maxLines = 1,
        overflow = TextOverflow.Ellipsis,
        modifier =
          Modifier.background(MaterialTheme.colorScheme.surface).padding(horizontal = 2.dp),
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
      Icon(
        glyph,
        contentDescription = null,
        modifier = turn,
        tint = MaterialTheme.colorScheme.primary,
      )
    }
  }
}
