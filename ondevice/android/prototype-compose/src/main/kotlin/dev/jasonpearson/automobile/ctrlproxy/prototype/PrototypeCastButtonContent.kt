package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.material.icons.Icons
import androidx.compose.material.icons.filled.Cast
import androidx.compose.material.icons.filled.CastConnected
import androidx.compose.material3.Icon
import androidx.compose.material3.IconButton
import androidx.compose.runtime.Composable
import androidx.compose.runtime.collectAsState
import androidx.compose.runtime.getValue
import androidx.compose.ui.Modifier
import androidx.compose.ui.semantics.semantics
import androidx.compose.ui.semantics.stateDescription
import dev.jasonpearson.automobile.protocol.PrototypeCastButtonNode
import dev.jasonpearson.automobile.protocol.PrototypeCastSimulator
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/**
 * A `castButton` node (#4091): the cast icon, enabled while a route is offered. A press connects its
 * player to the simulated route, or ends the session. It draws nothing when its `protocols` leave
 * out Google Cast, the one an Android device sends.
 */
@Composable
internal fun RenderPrototypeCastButton(
  rendered: PrototypeRenderNode,
  modifier: Modifier,
  interact: (PrototypeInteraction) -> Unit,
) {
  val node = rendered.source as? PrototypeCastButtonNode ?: return
  if (node.protocols?.contains(PrototypeCastSimulator.GOOGLE_CAST) == false) return
  val module =
    LocalPrototypeStackRuntime.current
      ?.platformRegistry
      ?.modules
      ?.filterIsInstance<PrototypeCastModule>()
      ?.firstOrNull()
  val state = module?.state?.collectAsState()?.value
  val status =
    (state?.get("state") as? JsonPrimitive)?.contentOrNull ?: PrototypeCastSimulator.UNAVAILABLE
  val device = (state?.get("deviceName") as? JsonPrimitive)?.contentOrNull.orEmpty()
  val connected = status == PrototypeCastSimulator.CONNECTED
  val offered =
    connected ||
      status == PrototypeCastSimulator.CONNECTING ||
      status == PrototypeCastSimulator.NOT_CONNECTED
  IconButton(
    onClick = {
      node.player?.let { module?.press(it) }
      node.onTap?.takeIf { it.isNotEmpty() }?.let { interact(PrototypeInteraction.Tap(it)) }
    },
    modifier =
      modifier.semantics {
        stateDescription =
          when {
            connected -> "Casting to $device"
            status == PrototypeCastSimulator.CONNECTING -> "Connecting to $device"
            offered -> "Not connected"
            else -> "No cast devices"
          }
      },
    enabled = offered,
  ) {
    Icon(
      if (connected) Icons.Filled.CastConnected else Icons.Filled.Cast,
      contentDescription = rendered.contentDescription ?: "Cast",
    )
  }
}
