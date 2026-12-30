package dev.jasonpearson.automobile.ctrlproxy.prototype

import androidx.compose.foundation.background
import androidx.compose.foundation.layout.Spacer
import androidx.compose.foundation.layout.fillMaxSize
import androidx.compose.material3.MaterialTheme
import androidx.compose.runtime.Composable
import androidx.compose.runtime.SideEffect
import androidx.compose.runtime.staticCompositionLocalOf
import androidx.compose.ui.Modifier
import androidx.compose.ui.graphics.Color

/**
 * Provided by a host whose whole window is the prototype, such as a stamped app: the renderer then
 * fills the window with the spec's `background` behind the content, and calls this with the colour
 * so the host can pick light or dark system bar icons. Without it nothing is painted, as an overlay
 * or an embedding app wants.
 */
@InternalAutoMobilePrototypeApi
val LocalPrototypePage = staticCompositionLocalOf<((Color) -> Unit)?> { null }

@Composable
internal fun PrototypePage() {
  val host = LocalPrototypePage.current ?: return
  val color = MaterialTheme.colorScheme.background
  Spacer(Modifier.fillMaxSize().background(color))
  SideEffect { host(color) }
}
