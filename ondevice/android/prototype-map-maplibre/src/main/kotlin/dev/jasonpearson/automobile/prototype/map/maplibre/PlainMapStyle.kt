package dev.jasonpearson.automobile.prototype.map.maplibre

/**
 * The one style the map draws: a flat background and nothing else. It names no source, no sprite
 * and no glyph URL, so loading it asks for nothing over the network, and no tile source or key is
 * bundled (#4098). The colour is the plain tile the iOS renderer fills with.
 */
internal object PlainMapStyle {
  const val BACKGROUND = "#F0F2ED"

  val json: String =
    """{"version":8,"name":"simee-plain","sources":{},""" +
      """"layers":[{"id":"background","type":"background","paint":{"background-color":"$BACKGROUND"}}]}"""
}
