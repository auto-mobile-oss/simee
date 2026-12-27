package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeSpec
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.CoroutineScope
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject

/**
 * A registered module that gives every runtime its own instance (#14257), so one prototype's state
 * never shows in another's `/platform`. The registered value is only a template: the runtime calls
 * [session] once and registers what it returns.
 */
@InternalAutoMobilePrototypeApi
interface PrototypePerRuntimeModule {
  fun session(scope: CoroutineScope): PrototypePlatformModule

  /** Called on what [session] returned when its runtime closes; the registered module stays. */
  fun detach() = Unit
}

/**
 * A module that needs the shown spec (#14257), such as one that loads the spec's media players. The
 * runtime calls [configure] when its platform modules start, on every replacement, and after a data
 * action when a player's queue is in `/data`.
 */
@InternalAutoMobilePrototypeApi
interface PrototypeSpecAwareModule {
  fun configure(spec: PrototypeSpec)
}

/**
 * A module that holds the microphone or the camera open (#4055). The runtime also calls [configure]
 * after a patch, so a capture whose controls the patch took away can end.
 */
@InternalAutoMobilePrototypeApi
interface PrototypeCapturingModule : PrototypeSpecAwareModule {
  /** Whether the prototype's window is on the screen; false too while the device is locked. */
  fun onScreen(visible: Boolean)
}

/** A module that shows uploaded assets. The runtime calls [useAssets] once, before `configure`. */
@InternalAutoMobilePrototypeApi
interface PrototypeAssetAwareModule {
  fun useAssets(source: PrototypeAssetSource?)
}

/**
 * A module whose queued results are not the call's result as they stand (#4055): the host queues
 * the ids of media items, and what the prototype gets depends on how the call asked for them.
 */
@InternalAutoMobilePrototypeApi
interface PrototypeScriptedResultModule {
  /** Throws [IllegalArgumentException] when [result] can never answer [call]. */
  fun checkScripted(call: String, result: JsonElement)

  /** What [call] gets for the queued [result]. */
  fun scripted(call: PlatformCall, result: JsonElement): PlatformCallResult
}

/** A module with a report of its own, shown by `inspect` as `modules.<name>.report` (#14277). */
@InternalAutoMobilePrototypeApi
interface PrototypePlatformReportSource {
  val platformReport: JsonObject?
}
