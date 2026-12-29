package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.foundation.background
import androidx.compose.foundation.clickable
import androidx.compose.foundation.gestures.detectTapGestures
import androidx.compose.foundation.interaction.MutableInteractionSource
import androidx.compose.foundation.layout.*
import androidx.compose.foundation.rememberScrollState
import androidx.compose.foundation.shape.RoundedCornerShape
import androidx.compose.foundation.verticalScroll
import androidx.compose.material3.*
import androidx.compose.runtime.*
import androidx.compose.ui.Alignment
import androidx.compose.ui.Modifier
import androidx.compose.ui.draw.alpha
import androidx.compose.ui.geometry.Rect
import androidx.compose.ui.input.pointer.pointerInput
import androidx.compose.ui.layout.Layout
import androidx.compose.ui.layout.boundsInRoot
import androidx.compose.ui.layout.onGloballyPositioned
import androidx.compose.ui.platform.LocalLayoutDirection
import androidx.compose.ui.semantics.*
import androidx.compose.ui.text.AnnotatedString
import androidx.compose.ui.unit.LayoutDirection
import androidx.compose.ui.unit.dp
import dev.jasonpearson.automobile.protocol.*

/**
 * Window-local measurements and the open `select` or `contextMenu`; never part of the spec state.
 */
internal class PrototypeMenuLayers {
  val bounds = mutableStateMapOf<String, Rect>()
  var windowBounds by mutableStateOf(Rect.Zero)
  var expandedSelect by mutableStateOf<String?>(null)
}

/** Roles that open a list without any spec state. */
private val PROTOTYPE_EXPANDING_ROLES = setOf("select", "contextMenu")

internal val LocalPrototypeMenuLayers = compositionLocalOf { PrototypeMenuLayers() }

/**
 * The parent, rather than the trigger sibling, anchors each menu and popover. Root ones use the
 * window.
 */
internal fun prototypeMenuParents(root: PrototypeRenderNode): Map<String, String> = buildMap {
  fun visit(node: PrototypeRenderNode) {
    node.children.forEach { child ->
      if (child.role == "menu" || child.role == "popover") put(child.identity, node.identity)
      visit(child)
    }
  }
  visit(root)
}

internal fun Modifier.prototypeMenuBounds(identity: String, layers: PrototypeMenuLayers): Modifier =
  onGloballyPositioned { coordinates ->
    layers.bounds[identity] = coordinates.boundsInRoot()
  }

/** A measured surface aligned to bottom-end, with both axes clamped inside this window. */
@Composable
private fun PrototypeMenuSurface(
  anchor: Rect,
  layers: PrototypeMenuLayers,
  modifier: Modifier,
  content: @Composable ColumnScope.() -> Unit,
) {
  val direction = LocalLayoutDirection.current
  Layout(
    content = {
      Surface(
        modifier.widthIn(min = 112.dp, max = 320.dp),
        shape = MaterialTheme.shapes.extraSmall,
        tonalElevation = 3.dp,
        shadowElevation = 3.dp,
      ) {
        Column(
          Modifier.verticalScroll(rememberScrollState()).padding(vertical = 8.dp),
          content = content,
        )
      }
    },
    modifier = Modifier.fillMaxSize(),
  ) { measurables, constraints ->
    val surface = measurables.single().measure(constraints.copy(minWidth = 0, minHeight = 0))
    val end = if (direction == LayoutDirection.Rtl) anchor.left else anchor.right - surface.width
    val x =
      (end - layers.windowBounds.left)
        .toInt()
        .coerceIn(0, (constraints.maxWidth - surface.width).coerceAtLeast(0))
    val placement =
      placePrototypeBubble(
        PrototypeTargetRect(anchor.left, anchor.top, anchor.right, anchor.bottom),
        PrototypeBubbleSize(surface.width.toFloat(), surface.height.toFloat()),
        PrototypeTargetRect(
          layers.windowBounds.left,
          layers.windowBounds.top,
          layers.windowBounds.right,
          layers.windowBounds.bottom,
        ),
        PrototypeBubbleOptions(direction == LayoutDirection.Rtl, "top", 0f, 0f, 0f),
      )
    val menuTop =
      if (placement.caret == "bottom" && anchor.top - layers.windowBounds.top >= surface.height)
        placement.y
      else anchor.bottom
    val y =
      (menuTop - layers.windowBounds.top)
        .toInt()
        .coerceIn(0, (constraints.maxHeight - surface.height).coerceAtLeast(0))
    layout(constraints.maxWidth, constraints.maxHeight) { surface.place(x, y) }
  }
}

@Composable
internal fun RenderPrototypeMenu(
  node: PrototypeRenderNode,
  modifier: Modifier,
  anchor: Rect,
  interact: (PrototypeInteraction) -> Unit,
) {
  val source = node.source as? PrototypeMenuNode ?: return
  val layers = LocalPrototypeMenuLayers.current
  Box(Modifier.fillMaxSize()) {
    Box(
      Modifier.fillMaxSize()
        .then(
          if (node.sheetOpen)
            Modifier.clickable {
              interact(PrototypeInteraction.SheetDismiss(source.openWhen))
            }
          else Modifier,
        )
        .semantics { node.testTag?.let { testTag = "$it:outside" } },
    )
    PrototypeMenuSurface(
      anchor,
      layers,
      modifier
        .prototypeModalSurface("scale")
        .then(
          if (node.sheetOpen) Modifier.pointerInput(Unit) { detectTapGestures {} } else Modifier,
        ),
    ) {
      PrototypeMenuRows(source.items, node.testTag, open = node.sheetOpen) { entry ->
        interact(PrototypeInteraction.CloseModal(source.openWhen, entry.onTap.orEmpty()))
      }
    }
  }
}

/** The rows of a `menu` or `contextMenu`, tagged `<testTag>.<index>`. */
@Composable
private fun PrototypeMenuRows(
  items: List<PrototypeMenuItem>,
  tag: String?,
  open: Boolean,
  choose: (PrototypeMenuEntry) -> Unit,
) {
  items.forEachIndexed { index, item ->
    when (item) {
      PrototypeMenuDivider -> HorizontalDivider()
      is PrototypeMenuEntry -> {
        val enabled = item.enabled != false
        val click =
          if (enabled) Modifier.clickable(enabled = open, role = Role.Button) { choose(item) }
          else Modifier
        Row(
          click
            .fillMaxWidth()
            .heightIn(min = 48.dp)
            .alpha(if (enabled) 1f else 0.38f)
            .semantics(mergeDescendants = true) {
              text = AnnotatedString(item.label)
              prototypePartTag(tag, index.toString())?.let { testTag = it }
              if (!enabled) disabled()
            }
            .padding(horizontal = 16.dp),
          horizontalArrangement = Arrangement.spacedBy(12.dp),
          verticalAlignment = Alignment.CenterVertically,
        ) {
          prototypeIcon(item.icon)?.let { Icon(it, contentDescription = null) }
          Text(item.label, Modifier.weight(1f).clearAndSetSemantics {})
          item.trailingText?.let { Text(it) }
        }
      }
    }
  }
}

internal const val PROTOTYPE_CONTEXT_MENU_ACTION_LABEL = "Show menu"

/** The child as drawn, with a long press (or TalkBack's long click) that opens the menu. */
@Composable
internal fun RenderPrototypeContextMenu(
  node: PrototypeRenderNode,
  modifier: Modifier,
  content: @Composable () -> Unit,
) {
  val layers = LocalPrototypeMenuLayers.current
  val presses = remember { MutableInteractionSource() }
  val open = { layers.expandedSelect = node.identity }
  Box(
    Modifier.prototypeMenuBounds(node.identity, layers)
      .then(modifier)
      .prototypeGestureObserver(
        LocalPrototypeGestureTaps.current,
        presses,
        onLongPress = open,
        onDoubleTap = null,
      )
      .semantics {
        onLongClick(label = PROTOTYPE_CONTEXT_MENU_ACTION_LABEL) {
          open()
          true
        }
      },
  ) {
    content()
  }
}

/** The open `contextMenu`'s entries, beside its child. */
@Composable
internal fun RenderPrototypeContextMenuItems(
  node: PrototypeRenderNode,
  interact: (PrototypeInteraction) -> Unit,
) {
  val source = node.source as? PrototypeContextMenuNode ?: return
  val layers = LocalPrototypeMenuLayers.current
  Box(Modifier.fillMaxSize()) {
    Box(
      Modifier.fillMaxSize()
        .clickable { layers.expandedSelect = null }
        .semantics { node.testTag?.let { testTag = "$it:outside" } },
    )
    PrototypeMenuSurface(layers.bounds[node.identity] ?: layers.windowBounds, layers, Modifier) {
      PrototypeMenuRows(source.items, node.testTag, open = true) { entry ->
        layers.expandedSelect = null
        entry.onTap?.let { interact(PrototypeInteraction.Tap(it)) }
      }
    }
  }
}

/** A window at least this wide anchors a popover to its parent; a narrower one draws a sheet. */
internal const val PROTOTYPE_POPOVER_MIN_WIDTH_DP = 600

/**
 * A `popover`: a surface beside its parent in a wide window, a sheet as tall as its content else.
 */
@Composable
internal fun RenderPrototypePopover(
  node: PrototypeRenderNode,
  modifier: Modifier,
  anchor: Rect,
  interact: (PrototypeInteraction) -> Unit,
  content: @Composable ColumnScope.() -> Unit,
) {
  val source = node.source as? PrototypePopoverNode ?: return
  val dismiss =
    if (node.sheetOpen)
      Modifier.clickable { interact(PrototypeInteraction.SheetDismiss(source.openWhen)) }
    else Modifier
  // Body taps stay off the area behind, which closes the popover.
  val body = if (node.sheetOpen) Modifier.pointerInput(Unit) { detectTapGestures {} } else Modifier
  BoxWithConstraints(Modifier.fillMaxSize()) {
    val wide = maxWidth >= PROTOTYPE_POPOVER_MIN_WIDTH_DP.dp
    val outside = Modifier.semantics { node.testTag?.let { testTag = "$it:outside" } }
    if (wide) {
      Box(Modifier.fillMaxSize().then(dismiss).then(outside))
      PrototypeMenuSurface(
        anchor,
        LocalPrototypeMenuLayers.current,
        modifier.prototypeModalSurface("scale").then(body),
      ) {
        Column(Modifier.padding(horizontal = 16.dp), content = content)
      }
    } else {
      val scrim = prototypeSheetScrimFallback(prototypePalette())
      Box(Modifier.fillMaxSize().background(scrim).then(dismiss).then(outside))
      Surface(
        modifier
          .prototypeModalSurface("slide")
          .align(Alignment.BottomCenter)
          .fillMaxWidth()
          .heightIn(max = maxHeight * 0.9f)
          .then(body),
        shape = RoundedCornerShape(topStart = 28.dp, topEnd = 28.dp),
        tonalElevation = 1.dp,
      ) {
        Column(
          Modifier.verticalScroll(rememberScrollState()).padding(16.dp),
          content = content,
        )
      }
    }
  }
}

@Composable
internal fun RenderPrototypeSelectOptions(
  node: PrototypeRenderNode,
  interact: (PrototypeInteraction) -> Unit,
) {
  val source = node.source as? PrototypeSelectNode ?: return
  val layers = LocalPrototypeMenuLayers.current
  Box(Modifier.fillMaxSize()) {
    Box(
      Modifier.fillMaxSize()
        .clickable { layers.expandedSelect = null }
        .semantics { node.testTag?.let { testTag = "$it:outside" } },
    )
    PrototypeMenuSurface(layers.bounds[node.identity] ?: layers.windowBounds, layers, Modifier) {
      source.options.forEach { option ->
        Row(
          Modifier.fillMaxWidth()
            .heightIn(min = 48.dp)
            .clickable(role = Role.Button) {
              layers.expandedSelect = null
              interact(
                PrototypeInteraction.Choose(source.stateKey, option.value, source.onTap.orEmpty()),
              )
            }
            .semantics {
              text = AnnotatedString(option.label)
              selected = option.value == node.selectedValue
              prototypeRadioOptionTag(node.testTag, option.value)?.let { testTag = it }
            }
            .padding(horizontal = 16.dp),
          verticalAlignment = Alignment.CenterVertically,
        ) {
          Text(option.label, Modifier.clearAndSetSemantics {})
        }
      }
    }
  }
}

/** Only an actually shown field or context menu keeps its transient list open. */
internal fun visiblePrototypeSelect(
  node: PrototypeRenderNode,
  identity: String,
): PrototypeRenderNode? {
  if (!node.visible || (node.role in PROTOTYPE_MODAL_ROLES && !node.sheetOpen)) return null
  if (node.role in PROTOTYPE_EXPANDING_ROLES && node.identity == identity) return node
  val children =
    if (node.role == "pager") listOfNotNull(node.children.getOrNull(node.page))
    else node.childrenForIdentity(identity)
  return children.firstNotNullOfOrNull { visiblePrototypeSelect(it, identity) }
}
