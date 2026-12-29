package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.app.Activity
import android.content.Context
import android.content.ContextWrapper
import android.view.TextureView
import androidx.compose.foundation.Image
import androidx.compose.foundation.background
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.layout.Box
import androidx.compose.foundation.layout.Column
import androidx.compose.foundation.layout.Row
import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.aspectRatio
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.foundation.layout.fillMaxWidth
import androidx.compose.foundation.layout.padding
import androidx.compose.foundation.layout.safeDrawing
import androidx.compose.foundation.layout.windowInsetsPadding
import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.ClosedCaption
import androidx.compose.material.icons.filled.ClosedCaptionDisabled
import androidx.compose.material.icons.filled.Fullscreen
import androidx.compose.material.icons.filled.FullscreenExit
import androidx.compose.material.icons.filled.Pause
import androidx.compose.material.icons.filled.PictureInPictureAlt
import androidx.compose.material.icons.filled.PlayArrow
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.material3.MaterialTheme
import androidx.compose.material3.Slider
import androidx.compose.material3.SliderDefaults
import androidx.compose.material3.Text
import androidx.compose.runtime.Composable
import androidx.compose.runtime.DisposableEffect
import androidx.compose.runtime.LaunchedEffect
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.getValue
import androidx.compose.runtime.key
import androidx.compose.runtime.mutableStateOf
import androidx.compose.runtime.remember
import androidx.compose.runtime.setValue
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.clipToBounds
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.graphics.Color
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.ContentScale
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.layout
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.layout.onSizeChanged
import androidx.compose.ui.layout.positionInRoot
import androidx.compose.ui.platform.LocalView
import androidx.compose.ui.semantics.contentDescription
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.testTag
import androidx.compose.ui.text.style.TextAlign
import androidx.compose.ui.unit.Constraints
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.constrainHeight
import androidx.compose.ui.unit.constrainWidth
import androidx.compose.ui.unit.dp
import androidx.compose.ui.viewinterop.AndroidView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import dev.jasonpearson.automobile.protocol.PrototypeMediaPool
import dev.jasonpearson.automobile.protocol.PrototypeScalar
import dev.jasonpearson.automobile.protocol.PrototypeVideoPlayerNode
import kotlin.math.roundToInt
import kotlinx.coroutines.delay
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.booleanOrNull
import kotlinx.serialization.json.contentOrNull

/** What a player without an authored height takes. */
private const val DEFAULT_ASPECT = 16f / 9f
private const val WHEN_VISIBLE = "whenVisible"

/**
 * A `videoPlayer` node (#4078): the picture of a player the host's [PrototypeMediaModule] runs,
 * with a poster until it plays and, unless `controls` is `none`, a play button, the time and a seek
 * bar. A player with an inline `source` lives as long as the node is composed.
 */
@Composable
internal fun RenderPrototypeVideoPlayer(
  rendered: PrototypeRenderNode,
  modifier: Modifier,
  interact: (PrototypeInteraction) -> Unit,
) {
  val node = rendered.source as? PrototypeVideoPlayerNode ?: return
  val session =
    LocalPrototypeStackRuntime.current
      ?.platformRegistry
      ?.modules
      ?.filterIsInstance<PrototypeMediaSession>()
      ?.firstOrNull()
  val wide = if (node.style?.width == null) modifier.fillMaxWidth() else modifier
  val sized = if (node.style?.height == null) wide.aspectRatio(DEFAULT_ASPECT) else wide
  val id = node.player ?: node.id
  Box(sized.background(Color.Black).clipToBounds(), Alignment.Center) {
    if (session == null || id == null) return@Box
    val options = node.videoOptions()
    // Another source or player is another node: the old one's player is released with it.
    key(session, rendered.identity, id, node.source, options, node.captions) {
      val slot = remember { PrototypeVideoSlot(id, node.source, options, node.captions.orEmpty()) }
      DisposableEffect(slot) {
        session.enter(slot)
        onDispose { session.leave(slot) }
      }
      SideEffect { slot.node = node }
      PrototypeVideoSurface(node, session, slot)
      node.positionKey?.let { PrototypeVideoPosition(it, session, slot, interact) }
    }
  }
}

private fun PrototypeVideoPlayerNode.videoOptions(): PrototypeVideoOptions {
  val auto = autoplay as? JsonPrimitive
  return PrototypeVideoOptions(
    loop = loop,
    muted = muted,
    startMs = startMs?.toLong() ?: 0L,
    autoplay =
      when {
        auto?.isString == true && auto.content == WHEN_VISIBLE ->
          PrototypeVideoOptions.Autoplay.WHEN_VISIBLE
        auto?.booleanOrNull == true -> PrototypeVideoOptions.Autoplay.ON
        else -> PrototypeVideoOptions.Autoplay.OFF
      },
    visibleThreshold = visibleThreshold ?: PrototypeMediaPool.DEFAULT_VISIBLE_THRESHOLD,
    resume = resumePosition != false,
  )
}

@Composable
private fun PrototypeVideoSurface(
  node: PrototypeVideoPlayerNode,
  session: PrototypeMediaSession,
  slot: PrototypeVideoSlot,
) {
  val picture = slot.picture
  val whenVisible = slot.options.autoplay == PrototypeVideoOptions.Autoplay.WHEN_VISIBLE
  val watch =
    if (!whenVisible) Modifier
    else
      Modifier.onGloballyPositioned {
        val shown = shownFraction(it.boundsInRoot(), it.size)
        session.visible(slot, shown, it.positionInRoot().y)
      }
  Box(Modifier.fillMaxSize().then(watch), Alignment.Center) {
    AndroidView(
      // A texture view clips, fades and moves with the Compose content around it.
      factory = { context -> TextureView(context).also { session.draw(slot, it) } },
      modifier = Modifier.videoFrame(node.contentScale, picture.aspect),
      onRelease = { session.draw(slot, null) },
    )
    val poster = node.poster
    if (poster != null && !picture.started) PrototypeVideoPoster(poster, node.contentScale)
    val tag = node.testTag ?: node.id ?: slot.playerId
    picture.note?.let {
      Text(
        "Video unavailable: $it",
        modifier = Modifier.padding(16.dp).semantics { testTag = "$tag/error" },
        color = Color.White,
        style = MaterialTheme.typography.bodySmall,
      )
    }
    if (picture.note == null)
      Column(Modifier.align(Alignment.BottomCenter), horizontalAlignment = Alignment.CenterHorizontally) {
        picture.caption?.let { PrototypeVideoCaption(it, tag) }
        if (node.controls != "none")
          PrototypeVideoControls(
            session,
            slot,
            tag,
            fullscreen = false.takeIf { node.fullscreen == true },
          )
      }
  }
}

/**
 * A player over everything the prototype draws, with the built-in controls whatever the node says
 * of its own: the spec's buttons are under it. Back and the last button put it back in its place.
 */
@Composable
internal fun PrototypeFullscreenVideo(session: PrototypeMediaSession, slot: PrototypeVideoSlot) {
  val picture = slot.picture
  val tag = slot.node?.let { it.testTag ?: it.id } ?: slot.playerId
  // A video that filled the window keeps the bars hidden through the small one, which has none: asked
  // on the way back, that window says there is nothing to hide.
  val filled = remember(slot) { !slot.small }
  if (filled) HidePrototypeSystemBars()
  Box(
    Modifier.fillMaxSize()
      .background(Color.Black)
      // Nothing under the picture hears a touch.
      .pointerInput(Unit) { detectTapGestures {} }
      .semantics { testTag = "$tag/fullscreenVideo" },
    Alignment.Center,
  ) {
    key(slot) {
      AndroidView(
        factory = { context -> TextureView(context).also { session.drawFull(slot, it) } },
        modifier = Modifier.videoFrame("fit", picture.aspect),
        onRelease = { session.drawFull(slot, null) },
      )
    }
    val poster = slot.node?.poster
    if (poster != null && !picture.started) PrototypeVideoPoster(poster, "fit")
    if (!slot.small) Column(
      Modifier.align(Alignment.BottomCenter).windowInsetsPadding(WindowInsets.safeDrawing),
      horizontalAlignment = Alignment.CenterHorizontally,
    ) {
      picture.caption?.let { PrototypeVideoCaption(it, tag) }
      PrototypeVideoControls(session, slot, tag, fullscreen = true)
    }
  }
}

/**
 * Keeps the page at the size it had while [small], and only cuts it off: laid out again for the
 * small window, a list could scroll the node away whose player is in it.
 */
@Composable
internal fun Modifier.keepSizeWhile(small: Boolean): Modifier {
  val kept = remember { arrayOfNulls<Constraints>(1) }
  return layout { measurable, constraints ->
    val before = kept[0].takeIf { small }
    if (before == null) kept[0] = constraints
    val placeable = measurable.measure(before ?: constraints)
    layout(
      constraints.constrainWidth(placeable.width),
      constraints.constrainHeight(placeable.height),
    ) {
      placeable.place(0, 0)
    }
  }
}

/** Hides the bars of an activity's window until this leaves; an overlay's window has none. */
@Composable
private fun HidePrototypeSystemBars() {
  val view = LocalView.current
  val window = remember(view) { view.context.activity()?.window }
  DisposableEffect(window) {
    val shown = window?.let { shownSystemBars(ViewCompat.getRootWindowInsets(it.decorView)) } ?: 0
    val bars =
      window?.takeIf { shown != 0 }?.let { WindowCompat.getInsetsController(it, it.decorView) }
    bars?.systemBarsBehavior =
      WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
    bars?.hide(shown)
    onDispose { bars?.show(shown) }
  }
}

/**
 * The status and navigation bars [insets] has on screen, so that a window that had one hidden keeps
 * it so. One by one: `isVisible` of a mask wants all of it, and `systemBars()` also holds the
 * caption bar, which a phone never shows.
 */
internal fun shownSystemBars(insets: WindowInsetsCompat?): Int =
  listOf(WindowInsetsCompat.Type.statusBars(), WindowInsetsCompat.Type.navigationBars())
    .filter { insets?.isVisible(it) != false }
    .fold(0, Int::or)

private tailrec fun Context.activity(): Activity? =
  when (this) {
    is Activity -> this
    is ContextWrapper -> baseContext.activity()
    else -> null
  }

/** How much of a node of [size] its clipped bounds in the window leave, from 0 to 1. */
internal fun shownFraction(bounds: Rect, size: IntSize): Double {
  val area = size.width.toDouble() * size.height
  if (area <= 0 || bounds.isEmpty) return 0.0
  return (bounds.width.toDouble() * bounds.height / area).coerceIn(0.0, 1.0)
}

/** The picture's size in a box: all of it for `fit`, over the edges for `crop`, or stretched. */
internal fun videoFrameSize(contentScale: String?, aspect: Float?, box: IntSize): IntSize {
  if (aspect == null || aspect <= 0f || contentScale == "fill" || box.height == 0) return box
  val wider = aspect > box.width.toFloat() / box.height
  val fullWidth = wider == (contentScale != "crop")
  return if (fullWidth) IntSize(box.width, (box.width / aspect).roundToInt())
  else IntSize((box.height * aspect).roundToInt(), box.height)
}

private fun Modifier.videoFrame(contentScale: String?, aspect: Float?): Modifier =
  layout { measurable, constraints ->
    val box = IntSize(constraints.maxWidth, constraints.maxHeight)
    val frame = videoFrameSize(contentScale, aspect, box)
    val placeable = measurable.measure(Constraints.fixed(frame.width, frame.height))
    layout(box.width, box.height) {
      placeable.place((box.width - frame.width) / 2, (box.height - frame.height) / 2)
    }
  }

@Composable
private fun PrototypeVideoPoster(asset: String, contentScale: String?) {
  var size by remember { mutableStateOf(IntSize.Zero) }
  Box(Modifier.fillMaxSize().onSizeChanged { size = it }) {
    if (size.width == 0 || size.height == 0) return@Box
    val state = rememberPrototypeImage(asset, PrototypeImageTarget(size.width, size.height))
    val image = (state as? PrototypeImageState.Ready)?.image as? BitmapPrototypeImage
    if (image != null)
      Image(
        rememberPrototypeImageBitmap(image, asset),
        contentDescription = null,
        modifier = Modifier.fillMaxSize(),
        contentScale =
          when (contentScale) {
            "crop" -> ContentScale.Crop
            "fill" -> ContentScale.FillBounds
            else -> ContentScale.Fit
          },
      )
  }
}

@Composable
private fun PrototypeVideoCaption(text: String, tag: String) {
  Text(
    text,
    modifier =
      Modifier.padding(horizontal = 16.dp, vertical = 8.dp)
        .background(Color.Black.copy(alpha = 0.75f))
        .padding(horizontal = 8.dp, vertical = 4.dp)
        .semantics { testTag = "$tag/caption" },
    color = Color.White,
    textAlign = TextAlign.Center,
    style = MaterialTheme.typography.bodyMedium,
  )
}

@Composable
private fun PrototypeVideoControls(
  session: PrototypeMediaSession,
  slot: PrototypeVideoSlot,
  tag: String,
  /** Whether the picture fills the window; null leaves the button for it out. */
  fullscreen: Boolean?,
) {
  val picture = slot.picture
  // Where a finger holds the bar; the player seeks once, when it lets go.
  var dragged by remember { mutableStateOf<Float?>(null) }
  val end = picture.durationMs.coerceAtLeast(0L)
  val position = dragged?.toLong() ?: picture.positionMs.coerceIn(0L, end)
  Row(
    Modifier.fillMaxWidth().background(Color.Black.copy(alpha = 0.5f)).padding(end = 12.dp),
    verticalAlignment = Alignment.CenterVertically,
  ) {
    IconButton(
      onClick = { session.toggle(slot) },
      modifier = Modifier.semantics { testTag = "$tag/play" },
    ) {
      Icon(
        if (picture.playing) Icons.Default.Pause else Icons.Default.PlayArrow,
        contentDescription = if (picture.playing) "Pause" else "Play",
        tint = Color.White,
      )
    }
    Text(
      "${mediaTime(position)} / ${mediaTime(end)}",
      modifier = Modifier.semantics { testTag = "$tag/time" },
      color = Color.White,
      style = MaterialTheme.typography.labelSmall,
    )
    Slider(
      value = position.toFloat(),
      onValueChange = { dragged = it },
      onValueChangeFinished = {
        dragged?.let { session.seek(slot, it.toLong()) }
        dragged = null
      },
      enabled = end > 0,
      valueRange = 0f..end.coerceAtLeast(1L).toFloat(),
      colors = SliderDefaults.colors(thumbColor = Color.White, activeTrackColor = Color.White),
      modifier =
        Modifier.weight(1f).padding(start = 12.dp).semantics {
          testTag = "$tag/seek"
          contentDescription = "Position"
        },
    )
    if (slot.captions.isNotEmpty())
      PrototypeVideoCaptionsButton(picture, tag, slot.captions) { session.nextCaptions(slot) }
    if (slot.node?.pictureInPicture == true && session.hasPictureInPicture)
      IconButton(
        onClick = { session.startPictureInPicture(slot) },
        modifier = Modifier.semantics { testTag = "$tag/pictureInPicture" },
      ) {
        Icon(
          Icons.Default.PictureInPictureAlt,
          contentDescription = "Picture in picture",
          tint = Color.White,
        )
      }
    if (fullscreen != null)
      IconButton(
        onClick = { session.toggleFullscreen(slot) },
        modifier = Modifier.semantics { testTag = "$tag/fullscreen" },
      ) {
        Icon(
          if (fullscreen) Icons.Default.FullscreenExit else Icons.Default.Fullscreen,
          contentDescription = if (fullscreen) "Exit full screen" else "Full screen",
          tint = Color.White,
        )
      }
  }
}

/** Goes through the caption tracks and off. */
@Composable
private fun PrototypeVideoCaptionsButton(
  picture: PrototypeVideoPicture,
  tag: String,
  captions: List<JsonObject>,
  next: () -> Unit,
) {
  fun JsonObject.text(key: String) = (get(key) as? JsonPrimitive)?.contentOrNull
  val on = captions.firstOrNull { it.text("id") == picture.captionTrack }
  IconButton(onClick = next, modifier = Modifier.semantics { testTag = "$tag/captions" }) {
    Icon(
      if (on == null) Icons.Default.ClosedCaptionDisabled else Icons.Default.ClosedCaption,
      contentDescription = "Captions: ${on?.text("label") ?: "off"}",
      tint = Color.White,
    )
  }
}

/** `75_000` is `1:15`. */
internal fun mediaTime(ms: Long): String {
  val seconds = ms / 1000
  return "${seconds / 60}:${(seconds % 60).toString().padStart(2, '0')}"
}

/** Mirrors the player's position into [positionKey], and seeks to a value written there. */
@Composable
private fun PrototypeVideoPosition(
  positionKey: String,
  session: PrototypeMediaSession,
  slot: PrototypeVideoSlot,
  interact: (PrototypeInteraction) -> Unit,
) {
  val state = LocalPrototypeStackSnapshot.current?.state.orEmpty()
  val value = (state[positionKey] as? PrototypeScalar.Numeric)?.value ?: return
  val mirror = remember(slot, positionKey) { PrototypePositionMirror(value) }
  LaunchedEffect(mirror, value) {
    if (mirror.changed(value)) {
      delay(PrototypePositionMirror.REST_MS)
      session.seek(slot, value.toLong())
      mirror.rested(value)
    }
  }
  val position = slot.picture.positionMs
  LaunchedEffect(mirror, value, position) {
    mirror.write(position)?.let { interact(PrototypeInteraction.MediaPosition(positionKey, it)) }
  }
}
