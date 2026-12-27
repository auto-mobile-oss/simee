package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.util.Log
import dev.jasonpearson.automobile.protocol.PrototypeTakenMedia
import kotlin.coroutines.CoroutineContext
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.withContext

/** Runs [block] while the prototype [id] is on the device, or returns false. */
fun interface PrototypeShownGate {
  suspend fun whileShown(id: String, block: () -> Unit): Boolean
}

/**
 * Answers the device media requests (#4055): `put_prototype_media_item`, `list_prototype_media`,
 * `read_prototype_media` and `remove_prototype_media`. Every request gets one `prototype_result`.
 * Items belong to a shown prototype, so each request names one. Names and bytes are never logged.
 */
class PrototypeMediaItemController(
  private val media: PrototypeDeviceMedia,
  private val takeUpload: suspend (String) -> PrototypeTakenMedia?,
  private val shown: PrototypeShownGate,
  private val sink: PrototypeResultSink,
  private val encodeBase64: (ByteArray) -> String,
  private val io: CoroutineContext = Dispatchers.IO,
) {
  suspend fun put(requestId: String?, prototype: String, upload: String, name: String?) =
    reply(requestId) {
      val taken =
        takeUpload(upload)
          ?: throw PrototypeMediaItemException("unknown_upload", "No committed media upload '$upload'.")
      val item = media.add(taken, name)
      if (!shown.whileShown(prototype) { media.claim(item, prototype) }) {
        media.discard(item)
        throw unknown(prototype)
      }
      sink.sendMediaItems(requestId, listOf(item.toJson()))
    }

  suspend fun list(requestId: String?, prototype: String) =
    reply(requestId) {
      requireShown(prototype)
      sink.sendMediaItems(requestId, media.list(prototype).map { it.toJson() })
    }

  suspend fun read(requestId: String?, prototype: String, item: String, offset: Long) =
    reply(requestId) {
      requireShown(prototype)
      val chunk = media.read(prototype, item, offset)
      sink.sendMediaChunk(requestId, encodeBase64(chunk.bytes), chunk.size)
    }

  suspend fun remove(requestId: String?, prototype: String, items: List<String>) =
    reply(requestId) {
      media.remove(prototype, items)
      sink.send(requestId, true, null)
    }

  private suspend fun requireShown(prototype: String) {
    if (!shown.whileShown(prototype) {}) throw unknown(prototype)
  }

  private fun unknown(prototype: String) =
    PrototypeMediaItemException("unknown_prototype", "Unknown or inactive prototype id: $prototype")

  private suspend fun reply(requestId: String?, action: suspend () -> Unit) {
    try {
      withContext(io) { action() }
    } catch (error: CancellationException) {
      throw error
    } catch (refused: PrototypeMediaItemException) {
      sink.sendMediaRefusal(requestId, refused.code, refused.message.orEmpty())
    } catch (@Suppress("TooGenericExceptionCaught") error: Exception) {
      // A decoder may throw anything; the request still gets its one answer.
      Log.w("PrototypeMediaItems", "Prototype media request failed", error)
      sink.send(requestId, false, "Prototype media request failed (${error.javaClass.simpleName})")
    }
  }
}
