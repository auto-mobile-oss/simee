package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.foundation.layout.WindowInsets
import androidx.compose.foundation.layout.WindowInsetsSides
import androidx.compose.foundation.layout.displayCutout
import androidx.compose.foundation.layout.ime
import androidx.compose.foundation.layout.only
import androidx.compose.foundation.layout.systemBars
import androidx.compose.foundation.layout.union
import androidx.compose.runtime.Composable

/** Nodes that keep their content clear of [prototypeSafeAreaInsets] and draw their colour behind. */
internal val PROTOTYPE_BAR_ROLES = setOf("topAppBar", "bottomNav")

/** The insets a node's `safeAreaPadding` asks for, or null when it has none. */
@Composable
internal fun prototypeSafeAreaInsets(node: PrototypeRenderNode): WindowInsets? {
  val safeArea = node.safeArea ?: return null
  val floor = LocalPrototypeInsetFloor.current
  var insets: WindowInsets = WindowInsets(0, 0, 0, 0)
  for (type in safeArea.types) {
    insets =
      insets.union(
        when (type) {
          "systemBars" -> WindowInsets.systemBars.union(floor.asComposeInsets())
          "cutout" -> WindowInsets.displayCutout
          "ime" -> WindowInsets.ime
          else -> WindowInsets(0, 0, 0, 0)
        },
      )
  }
  val sides =
    safeArea.edges
      .map { edge ->
        when (edge) {
          "top" -> WindowInsetsSides.Top
          "bottom" -> WindowInsetsSides.Bottom
          "start" -> WindowInsetsSides.Start
          "end" -> WindowInsetsSides.End
          else -> WindowInsetsSides.Start
        }
      }
      .reduce { sides, next -> sides + next }
  return insets.only(sides)
}
