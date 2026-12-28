package dev.jasonpearson.automobile.ctrlproxy.prototype

/**
 * Keeps a `videoPlayer`'s `positionKey` and its player in step (#4078). The player's position is
 * written to the key; a value someone else wrote, such as a slider bound to the key, holds those
 * writes until it rests, and then the player seeks to it. The Swift twin is
 * `PrototypePositionMirror`.
 */
internal class PrototypePositionMirror(initial: Double) {
  /** The key's value as last agreed on. */
  private var agreed = initial
  /** A position written that the state doesn't show yet. */
  private var written: Double? = null
  private var held = false

  /** The key now reads [value]. True when another writer put it there: seek once it rests. */
  fun changed(value: Double): Boolean {
    if (value == written) {
      written = null
      agreed = value
      return false
    }
    if (value == agreed && !held) return false
    written = null
    held = true
    return true
  }

  /** The player was sent to [value], which had rested. */
  fun rested(value: Double) {
    agreed = value
    held = false
  }

  /** What to write for a player at [positionMs], or null for nothing. */
  fun write(positionMs: Long): Double? {
    val position = positionMs.toDouble()
    if (held || written != null || position == agreed) return null
    written = position
    return position
  }

  companion object {
    /** How long a value stays still before the player seeks to it: a finger that let go. */
    const val REST_MS = 250L
  }
}
