package dev.jasonpearson.automobile.prototype.appshell

import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMapModule
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import dev.jasonpearson.automobile.prototype.map.maplibre.MapLibrePrototypeEngine

/** The template's name in its `capabilities.json`. */
internal const val APP_SHELL_TEMPLATE = "map"

/** Draws `map` nodes with MapLibre over a plain offline style, as ProtoViewer does (#4684). */
@OptIn(InternalAutoMobilePrototypeApi::class)
internal fun templateModules(): List<PrototypePlatformModule> =
  listOf(PrototypeMapModule(MapLibrePrototypeEngine()))
