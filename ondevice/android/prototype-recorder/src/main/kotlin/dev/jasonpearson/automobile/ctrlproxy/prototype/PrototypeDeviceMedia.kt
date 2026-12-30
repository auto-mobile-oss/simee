package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeAssetContract
import dev.jasonpearson.automobile.protocol.PrototypeMediaContract
import dev.jasonpearson.automobile.protocol.PrototypeTakenMedia
import java.io.File
import java.io.IOException
import java.io.RandomAccessFile
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale
import java.util.TimeZone
import java.util.UUID
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive

/** What a device reads from a media file: sizes as drawn, after EXIF or track rotation. */
class PrototypeMediaFacts(
  val width: Int? = null,
  val height: Int? = null,
  val durationMs: Long? = null,
  /** A JPEG of at most [PrototypeDeviceMedia.THUMBNAIL_PX] on its long side. */
  val thumbnail: ByteArray? = null,
)

/** Reads a media file. Null when it is an image nothing here can decode. */
fun interface PrototypeMediaProbe {
  fun read(file: File, kind: PrototypeMediaKind): PrototypeMediaFacts?
}

/** A refused media item request; [code] is the reply's `mediaCode`. */
class PrototypeMediaItemException(val code: String, message: String) : Exception(message)

/** Runs [block] while the prototype [id] is on the device, or returns false. */
fun interface PrototypeShownGate {
  suspend fun whileShown(id: String, block: () -> Unit): Boolean
}

/** The device media items a queued `{media: [ids]}` names; null when [result] is anything else. */
fun scriptedMediaIds(result: JsonElement): List<String>? {
  val list = (result as? JsonObject)?.takeIf { it.size == 1 }?.get("media") as? JsonArray
  return list
    ?.map { (it as? JsonPrimitive)?.takeIf { id -> id.isString }?.content }
    ?.takeIf { ids -> ids.all { it != null && PrototypeAssetContract.isMediaId(it) } }
    ?.filterNotNull()
}

/** One chunk of an item's bytes, and how long the whole file is. */
class PrototypeMediaChunk(val bytes: ByteArray, val size: Long)

/**
 * The device media items (#4055) of the prototypes a host shows: what an answered pick or
 * capture, a voice note, or a host's injection put in [store], and which prototype each belongs to.
 *
 * Items are not uploads. An upload becomes an item by leaving the upload receiver ([add]), so the
 * delayed cleanup of a dismissed prototype's uploads can't delete one; an item goes when its own
 * prototype has left the screen ([departed]), and a show of the same id in place keeps it.
 */
class PrototypeDeviceMedia(
  private val store: PrototypeMediaStore,
  private val probe: PrototypeMediaProbe,
  /** Ids whose bytes are gone, thumbnails included, for the decoded-image cache. */
  private val onRemoved: (Set<String>) -> Unit = {},
) {
  // Item id to prototype id, in the order the items came.
  private val owners = LinkedHashMap<String, String>()

  /** Moves [taken] into the store as an item nobody owns yet; the caller claims or discards it. */
  fun add(taken: PrototypeTakenMedia, name: String?): PrototypeMediaItem =
    store(taken.file, taken.info.mimeType, PrototypeMediaSource.INJECTED, name)

  /**
   * Makes the recording in [file] an item of [prototype] (#4055); null, with nothing kept, when the
   * prototype has gone or [wanted] says no.
   */
  suspend fun keepRecording(
    file: File,
    mimeType: String,
    durationMs: Long,
    prototype: String,
    shown: PrototypeShownGate,
    wanted: () -> Boolean,
  ): PrototypeMediaItem? {
    val item = store(file, mimeType, PrototypeMediaSource.MICROPHONE, null, durationMs)
    var claimed = false
    try {
      shown.whileShown(prototype) {
        if (wanted()) {
          claim(item, prototype)
          claimed = true
        }
      }
    } finally {
      if (!claimed) discard(item)
    }
    return item.takeIf { claimed }
  }

  /** [durationMs] stands in for a length the file's own metadata doesn't give. */
  private fun store(
    file: File,
    mimeType: String,
    source: PrototypeMediaSource,
    name: String?,
    durationMs: Long? = null,
  ): PrototypeMediaItem {
    try {
      val kind =
        PrototypeMediaKind.entries.firstOrNull {
          it.name.lowercase() == mimeType.substringBefore('/')
        } ?: throw PrototypeMediaItemException("unsupported_mime_type", "$mimeType is no media item.")
      val facts =
        probe.read(file, kind)
          ?: throw PrototypeMediaItemException(
            "content_mismatch",
            "This device can't decode the image.",
          )
      val result =
        store.putFile(
          kind,
          mimeType,
          file,
          source,
          facts.width,
          facts.height,
          facts.durationMs ?: durationMs,
          name?.take(MAX_NAME_LENGTH)?.takeIf { it.isNotEmpty() },
          facts.thumbnail,
        )
      return when (result) {
        is PrototypeMediaPutResult.Stored -> result.item
        is PrototypeMediaPutResult.Rejected ->
          throw PrototypeMediaItemException(
            if (result.reason == PrototypeMediaRejection.STORAGE_FAILURE) "storage_failure"
            else result.reason.detail,
            result.message,
          )
      }
    } finally {
      // Gone already when the store took it.
      file.delete()
    }
  }

  @Synchronized
  fun claim(item: PrototypeMediaItem, prototype: String) {
    owners[item.id] = prototype
  }

  fun discard(item: PrototypeMediaItem) = drop(listOf(item.id))

  fun lookup(id: String): PrototypeMediaItem? = store.lookup(id)

  /** Where a player finds the video or audio item [id]; null for a picture, or without one. */
  fun playableUri(id: String): String? =
    store
      .lookup(id)
      ?.takeIf { it.kind != PrototypeMediaKind.IMAGE }
      ?.let { store.file(it.id)?.toURI()?.toString() }

  fun list(prototype: String): List<PrototypeMediaItem> =
    owned(prototype).mapNotNull { store.lookup(it) }

  fun remove(prototype: String, ids: List<String>) {
    val owned = owned(prototype)
    drop(ids.filter { it in owned })
  }

  /** The bytes of one of [prototype]'s items, or of its thumbnail, from [offset]. */
  fun read(prototype: String, id: String, offset: Long): PrototypeMediaChunk {
    val file = if (id.substringBefore('/') in owned(prototype)) store.file(id) else null
    if (file == null || !file.isFile) {
      throw PrototypeMediaItemException("unknown_item", "The prototype has no media item $id.")
    }
    try {
      RandomAccessFile(file, "r").use { input ->
        val size = input.length()
        if (offset !in 0..size) {
          throw PrototypeMediaItemException("offset_mismatch", "The item has $size bytes.")
        }
        val length = minOf(size - offset, PrototypeMediaContract.MAX_PROTOTYPE_MEDIA_CHUNK_BYTES.toLong())
        val bytes = ByteArray(length.toInt())
        input.seek(offset)
        input.readFully(bytes)
        return PrototypeMediaChunk(bytes, size)
      }
    } catch (error: IOException) {
      throw PrototypeMediaItemException("storage_failure", "Cannot read the item: ${error.message}")
    }
  }

  /**
   * Names what [prototypes] held as they leave, and returns what drops it once their windows are
   * gone. Items added in between, even for a new prototype of the same id, are not among them.
   */
  @Synchronized
  fun departed(prototypes: Set<String>): () -> Unit {
    val gone = owners.filterValues { it in prototypes }.keys.toList()
    gone.forEach(owners::remove)
    return { drop(gone) }
  }

  /** What a previous process left in the cache directory. */
  fun purgeLeftovers() = store.clear()

  @Synchronized
  private fun owned(prototype: String): Set<String> =
    owners.filterValues { it == prototype }.keys.toSet()

  private fun drop(ids: List<String>) {
    if (ids.isEmpty()) return
    val thumbnails = ids.mapNotNull { store.lookup(it)?.thumbnail }
    synchronized(this) { ids.forEach(owners::remove) }
    ids.forEach(store::remove)
    onRemoved((ids + thumbnails).toSet())
  }

  companion object {
    const val THUMBNAIL_PX = 512
    private const val MAX_NAME_LENGTH = 255
  }
}

/** Uploaded assets, and device media items under their `media:` ids, for the image cache. */
class PrototypeMediaAssetSource(
  private val assets: PrototypeAssetSource,
  private val items: PrototypeMediaStore,
) : PrototypeAssetSource by assets {
  override fun lookup(id: String): PrototypeAssetInfo? {
    if (!PrototypeAssetContract.isMediaId(id)) return assets.lookup(id)
    val item = items.lookup(id.substringBefore('/')) ?: return null
    return when {
      id == item.thumbnail -> PrototypeAssetInfo(id, "image/jpeg", 0)
      id == item.id && item.kind == PrototypeMediaKind.IMAGE ->
        PrototypeAssetInfo(id, item.mimeType, item.bytes)
      else -> null
    }
  }

  override fun read(id: String): ByteArray? =
    if (PrototypeAssetContract.isMediaId(id)) items.read(id) else assets.read(id)
}

/** Items kept in [directory], which must be the store's alone. */
fun prototypeMediaItemStore(directory: File): PrototypeMediaStore =
  DefaultPrototypeMediaStore(
    PrototypeAssetDirectory(directory),
    newId = { UUID.randomUUID().toString() },
    // java.time needs API 26.
    clock = {
      SimpleDateFormat("yyyy-MM-dd'T'HH:mm:ss.SSS'Z'", Locale.ROOT)
        .apply { timeZone = TimeZone.getTimeZone("UTC") }
        .format(Date())
    },
  )
