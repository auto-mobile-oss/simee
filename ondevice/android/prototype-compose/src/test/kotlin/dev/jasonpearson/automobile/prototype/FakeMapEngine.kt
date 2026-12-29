package dev.jasonpearson.automobile.prototype

import android.content.Context
import android.view.View
import androidx.lifecycle.Lifecycle
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCamera
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCommand
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapCoordinate
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapDrawnRoute
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapEngine
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapPoint
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapStyle
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapSurface

/** A map library that draws nothing: it records what it is told, and projects linearly. */
internal class FakeMapSurface(context: Context) : PrototypeMapSurface {
  override val view = View(context)
  val commands = mutableListOf<PrototypeMapCommand>()
  var drawnRoutes: List<PrototypeMapDrawnRoute> = emptyList()
    private set

  var releases = 0
    private set

  private var listener: PrototypeMapSurface.Listener? = null
  val listening: Boolean
    get() = listener != null

  override fun apply(command: PrototypeMapCommand) {
    commands += command
    listener?.onProjectionChanged()
  }

  override fun setRoutes(routes: List<PrototypeMapDrawnRoute>) {
    drawnRoutes = routes
  }

  /** 10,000 pixels a degree around San Francisco: the test markers land apart and on screen. */
  override fun project(coordinate: PrototypeMapCoordinate) =
    PrototypeMapPoint(
      ((coordinate.lng + 122.43) * 10_000).toFloat(),
      ((37.78 - coordinate.lat) * 10_000).toFloat(),
    )

  override fun setListener(listener: PrototypeMapSurface.Listener?) {
    this.listener = listener
  }

  fun moveStarted() = listener?.onCameraMoveStarted()

  fun idle(camera: PrototypeMapCamera) = listener?.onCameraIdle(camera)

  override fun release() {
    releases++
  }
}

internal class FakeMapEngine(
  override val backend: String = "maplibre",
  private val unavailable: String? = null,
) : PrototypeMapEngine {
  val surfaces = mutableListOf<FakeMapSurface>()

  override fun unavailable(context: Context): String? = unavailable

  override fun create(
    context: Context,
    lifecycle: Lifecycle,
    style: PrototypeMapStyle,
  ): PrototypeMapSurface = FakeMapSurface(context).also { surfaces += it }
}
