package dev.jasonpearson.automobile.prototype.appshell

import android.content.Context
import dev.jasonpearson.automobile.ctrlproxy.prototype.AndroidPrototypeMediaProbe
import dev.jasonpearson.automobile.ctrlproxy.prototype.InternalAutoMobilePrototypeApi
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeAudioRecorderModule
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeDeviceMedia
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaItem
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaKind
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeMediaProbe
import dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeRecordingFiles
import dev.jasonpearson.automobile.ctrlproxy.prototype.prototypeMediaItemStore
import java.io.File

/**
 * What the app's prototype recorded (#5704): device media items in the app's cache, under `media:`
 * ids, until that prototype leaves the screen for good. The app has one prototype, so whose an item
 * is never matters.
 */
@OptIn(InternalAutoMobilePrototypeApi::class)
internal class AppShellMedia(cacheDir: File, probe: PrototypeMediaProbe) {
  private val store = prototypeMediaItemStore(File(cacheDir, "prototype-media-items"))
  private val items = PrototypeDeviceMedia(store, probe)

  /** Recordings that aren't items yet. */
  val recordings = PrototypeRecordingFiles(File(cacheDir, "prototype-recordings"))

  init {
    // What a previous process left.
    items.purgeLeftovers()
    recordings.purgeLeftovers()
  }

  suspend fun keep(
    file: File,
    durationMs: Long,
    prototype: String,
    wanted: () -> Boolean,
  ): PrototypeMediaItem? =
    items.keepRecording(
      file,
      PrototypeAudioRecorderModule.MIME_TYPE,
      durationMs,
      prototype,
      { _, block ->
        // Before [clear], which then drops the item, or after it, when it isn't wanted any more.
        synchronized(this) { block() }
        true
      },
      wanted,
    )

  fun lookup(id: String): PrototypeMediaItem? = store.lookup(id)

  fun file(id: String): File? = store.file(id)

  /** The bytes of an item that is a picture, or of an item's thumbnail; null for a sound. */
  fun image(id: String): ByteArray? {
    val item = store.lookup(id.substringBefore('/')) ?: return null
    val picture = id == item.thumbnail || (id == item.id && item.kind == PrototypeMediaKind.IMAGE)
    return if (picture) store.read(id) else null
  }

  /** Call once the prototype's runtime has closed: nothing can show its items any more. */
  fun clear() = synchronized(this) { store.list().forEach(items::discard) }

  companion object {
    private var process: AppShellMedia? = null

    /** The process's one store, since a new one takes files it doesn't know for leftovers. */
    @Synchronized
    fun of(context: Context): AppShellMedia =
      process
        ?: AppShellMedia(context.applicationContext.cacheDir, AndroidPrototypeMediaProbe()).also {
          process = it
        }
  }
}
