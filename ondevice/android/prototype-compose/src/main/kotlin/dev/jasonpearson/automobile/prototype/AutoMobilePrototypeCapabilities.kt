package dev.jasonpearson.automobile.prototype

import android.os.Build
import dev.jasonpearson.automobile.ctrlproxy.prototype.prototypeShaderCapabilities
import dev.jasonpearson.automobile.protocol.PrototypeCapabilityLists

/** Entry point for the embedded prototype renderer. */
object AutoMobilePrototype {
  /**
   * The spec features this renderer supports. The embedding app checks a spec's required
   * capabilities against this set.
   */
  val capabilities: Set<String>
    get() = capabilitiesForSdk(Build.VERSION.SDK_INT)

  fun capabilities(platform: PrototypePlatform): Set<String> =
    (capabilities + platform.registry.capabilities).toSortedSet()

  internal fun capabilitiesForSdk(sdkInt: Int): Set<String> =
    (baseCapabilities + prototypeShaderCapabilities(sdkInt)).sorted().toSet()

  private val baseCapabilities: List<String> = PrototypeCapabilityLists.RENDERER
}
