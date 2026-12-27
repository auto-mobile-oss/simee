package dev.jasonpearson.automobile.ctrlproxy.prototype

/**
 * Drops the uploads a dismissal retired, except the ids in `inUse`. It runs once the dismissed
 * windows are gone, which is after the host may have uploaded files for the next prototype: those
 * are not the dismissal's and stay.
 */
fun interface PrototypeAssetRelease {
  fun drop(inUse: Set<String>)
}

/** Keep outgoing windows observable and their assets readable until actual detach. */
class PrototypeExitResources {
  private data class Exit(
    val finish: () -> Unit,
    val surfaceId: String?,
    val metadata: () -> PrototypeWindowMetadata?,
  )

  private val owners = linkedMapOf<Any, Exit>()
  private var cleanup: (() -> Unit)? = null
  private val drops = mutableListOf<() -> Unit>()

  @Synchronized
  fun retain(
    owner: Any,
    finish: () -> Unit = {},
    surfaceId: String? = null,
    metadata: () -> PrototypeWindowMetadata? = { null },
  ) {
    owners[owner] = Exit(finish, surfaceId, metadata)
  }

  fun release(owner: Any) {
    val pending =
      synchronized(this) {
        owners.remove(owner)
        if (owners.isEmpty()) pending() else emptyList()
      }
    pending.forEach { it() }
  }

  fun whenIdle(block: () -> Unit) {
    val idle =
      synchronized(this) {
        if (owners.isEmpty()) true
        else {
          cleanup = block
          false
        }
      }
    if (idle) block()
  }

  /** [whenIdle] for work that a later dismissal's must not replace: each block runs once. */
  fun afterExits(block: () -> Unit) {
    val idle = synchronized(this) { owners.isEmpty().also { if (!it) drops += block } }
    if (idle) block()
  }

  /** The waiting cleanup, taken out; callers hold the lock. */
  private fun pending(): List<() -> Unit> =
    (drops + listOfNotNull(cleanup)).also {
      drops.clear()
      cleanup = null
    }

  fun drain() {
    val (exits, pending) =
      synchronized(this) {
        (owners.values.toList() to pending()).also { owners.clear() }
      }
    exits.forEach { it.finish() }
    pending.forEach { it() }
  }

  @Synchronized
  fun count(surfaceId: String?): Int =
    owners.values.count { surfaceId == null || it.surfaceId == surfaceId }

  fun metadata(surfaceId: String?): PrototypeWindowMetadata? {
    val exit =
      synchronized(this) {
        owners.values.lastOrNull { surfaceId == null || it.surfaceId == surfaceId }
      } ?: return null
    val result = exit.metadata() ?: return null
    val motion = result.motion ?: PrototypeMotionState.Settled
    return result.copy(
      opaque = false,
      motion = motion.copy(active = motion.active.coerceAtLeast(1)),
    )
  }
}
