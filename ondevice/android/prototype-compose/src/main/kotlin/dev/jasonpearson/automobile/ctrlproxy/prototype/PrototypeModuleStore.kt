package dev.jasonpearson.automobile.ctrlproxy.prototype

import android.content.Context
import dev.jasonpearson.automobile.protocol.PrototypeStoredValues
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import java.util.concurrent.CopyOnWriteArrayList
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.contentOrNull

/**
 * What a built-in fake keeps for each prototype (#4094), one text per prototype id. The text may
 * carry a token, so an implementation must never put it in an error.
 */
@InternalAutoMobilePrototypeApi
interface PrototypeModuleStore {
  fun load(id: String): String?

  fun save(id: String, text: String)

  /** Whether there was a text to delete. */
  fun delete(id: String): Boolean
}

/**
 * [module]'s texts in the Keystore-encrypted store that `storage.secure` uses, apart from its
 * values.
 */
@InternalAutoMobilePrototypeApi
class SecurePrototypeModuleStore(
  private val module: String,
  private val values: () -> PrototypeSecureValueStore,
) : PrototypeModuleStore {
  // `#` can't be in a state key, so no spec's `storage.secure` can name this value.
  private val key = "state:#$module"

  private fun entry(id: String) = "$module#$id"

  override fun load(id: String): String? =
    (values().load(entry(id))?.values?.get(key) as? JsonPrimitive)?.contentOrNull

  override fun save(id: String, text: String) =
    values().save(entry(id), PrototypeStoredValues(1, mapOf(key to JsonPrimitive(text))))

  override fun delete(id: String): Boolean = values().delete(entry(id)) > 0

  companion object {
    /** Lazy, so that registering the module touches neither the files nor the Keystore. */
    fun keystoreBacked(module: String, context: Context): PrototypeModuleStore =
      SecurePrototypeModuleStore(module) {
        PrototypeSecureValueStores.inDirectory(
          prototypeStorageRoot(context.applicationContext.filesDir),
        )
      }
  }
}

/** A module that holds what a [PrototypeModuleStore] keeps for the prototype it shows. */
@InternalAutoMobilePrototypeApi
interface PrototypeStoredModule {
  /** The host deleted what is stored for [id]. */
  fun cleared(id: String)
}

/** `clear_prototype_storage` deletes a text here, and the prototypes showing it follow. */
@InternalAutoMobilePrototypeApi
abstract class PrototypeShownModules {
  private val shown = CopyOnWriteArrayList<PrototypeStoredModule>()

  internal fun add(module: PrototypeStoredModule) {
    shown.addIfAbsent(module)
  }

  internal fun remove(module: PrototypeStoredModule) {
    shown.remove(module)
  }

  /** The number of texts deleted for [id]: 0 or 1. */
  fun clear(id: String, store: PrototypeModuleStore): Int {
    val deleted = store.delete(id)
    shown.forEach { it.cleared(id) }
    return if (deleted) 1 else 0
  }
}

/** A module that takes effect only once the runtime can also write the call's result. */
@InternalAutoMobilePrototypeApi
interface PrototypeStagedCallModule : PrototypePlatformModule {
  /** Turns what the host queued for [call] into this module's own answer. */
  fun outcome(call: PlatformCall, outcome: PlatformCallResult): PlatformCallResult

  /** Where the runtime writes [call]'s result when the action has no `into`; null for nowhere. */
  fun defaultInto(call: String): String? = null

  /** Whether success removes `into` instead of writing the result there. */
  fun removesInto(call: String): Boolean = false

  /** Applies the change behind a success; an error means nothing changed. */
  fun commit(callId: String): PlatformError?

  fun discard(callId: String)
}
