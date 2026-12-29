package dev.jasonpearson.automobile.ctrlproxy.prototype

import java.util.concurrent.CopyOnWriteArraySet
import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.channels.awaitClose
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.buffer
import kotlinx.coroutines.flow.callbackFlow
import kotlinx.coroutines.flow.conflate

/**
 * Carries what the user did from the manifest components the system starts to the runtime that
 * shows the prototype. A response with no runtime, such as a tap after the prototype closed, waits
 * for the next one that shows the same prototype.
 */
internal class PrototypeNotificationHub(private val capacity: Int = 64) {
  private val lock = Any()
  private val waiting = ArrayDeque<PrototypeNotificationResponse>()
  private val listeners = linkedMapOf<Any, Pair<String, (PrototypeNotificationResponse) -> Unit>>()
  private val watchers = CopyOnWriteArraySet<() -> Unit>()

  /** The newest runtime of the prototype gets the response, as the one the user sees. */
  fun deliver(response: PrototypeNotificationResponse) {
    synchronized(lock) {
      val listener = listeners.values.lastOrNull { it.first == response.prototypeId }?.second
      if (listener != null) listener(response)
      else {
        if (waiting.size == capacity) waiting.removeFirst()
        waiting.addLast(response)
      }
    }
  }

  fun changed() = watchers.forEach { it() }

  fun responses(prototypeId: String): Flow<PrototypeNotificationResponse> = callbackFlow {
    val key = Any()
    synchronized(lock) {
      val mine = waiting.filter { it.prototypeId == prototypeId }
      waiting.removeAll(mine)
      mine.forEach { trySend(it) }
      val listener: (PrototypeNotificationResponse) -> Unit = { trySend(it) }
      listeners[key] = prototypeId to listener
    }
    awaitClose { synchronized(lock) { listeners.remove(key) } }
  }
    .buffer(capacity, BufferOverflow.DROP_OLDEST)

  val changes: Flow<Unit> = callbackFlow {
    val watcher: () -> Unit = { trySend(Unit) }
    watchers.add(watcher)
    awaitClose { watchers.remove(watcher) }
  }
    .conflate()

  companion object {
    val shared = PrototypeNotificationHub()
  }
}
