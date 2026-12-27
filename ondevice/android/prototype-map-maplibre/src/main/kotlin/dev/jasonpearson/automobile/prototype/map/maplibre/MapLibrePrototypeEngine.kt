package dev.jasonpearson.automobile.prototype.map.maplibre

import android.content.Context
import android.content.pm.PackageManager
import androidx.lifecycle.Lifecycle
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapEngine
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapStyle
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapSurface
import org.maplibre.android.MapLibre
import org.maplibre.android.module.http.HttpRequestUtil

/**
 * Draws `map` nodes with MapLibre Native over [PlainMapStyle]. Register it in a
 * `PrototypeMapModule` and the host advertises `prototype_platform_map_v1` and
 * `prototype_platform_map_maplibre_v1`; a host that links nothing else of MapLibre's advertises
 * neither. Every style the spec asks for, `streets` included, is drawn plain: the build bundles no
 * tile source or key, and the contract names none.
 */
class MapLibrePrototypeEngine : PrototypeMapEngine {
  override val backend = BACKEND

  /** MapLibre's Android build draws with Vulkan only, and its manifest requires version 1.0. */
  override fun unavailable(context: Context): String? =
    if (
      context.packageManager.hasSystemFeature(
        PackageManager.FEATURE_VULKAN_HARDWARE_VERSION,
        VULKAN_1_0,
      )
    )
      null
    else "this device has no Vulkan 1.0"

  override fun create(
    context: Context,
    lifecycle: Lifecycle,
    style: PrototypeMapStyle,
  ): PrototypeMapSurface {
    MapLibreSetup.ensure(context)
    return MapLibreSurface(context, lifecycle)
  }

  companion object {
    /** The contract's `backend` value for this engine. */
    const val BACKEND = "maplibre"

    /** The version MapLibre's own manifest asks for. */
    private const val VULKAN_1_0 = 0x400003
  }
}

/** Process-wide MapLibre state, set once before the first map is built. */
internal object MapLibreSetup {
  private var done = false

  @Synchronized
  fun ensure(context: Context) {
    if (done) return
    MapLibre.getInstance(context.applicationContext)
    // Both locks: the library is told it is offline, and its HTTP client refuses every request.
    MapLibre.setConnected(false)
    HttpRequestUtil.setOkHttpClient(BlockedMapNetwork.factory)
    done = true
  }
}
