package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeAssetContract
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.intOrNull

/** The device media items a queued `{media: [ids]}` names; null when [result] is anything else. */
internal fun scriptedMediaIds(result: JsonElement): List<String>? {
  val list = (result as? JsonObject)?.takeIf { it.size == 1 }?.get("media") as? JsonArray
  return list
    ?.map { (it as? JsonPrimitive)?.takeIf { id -> id.isString }?.content }
    ?.takeIf { ids -> ids.all { it != null && PrototypeAssetContract.isMediaId(it) } }
    ?.filterNotNull()
}

/**
 * `mediaLibrary` and `camera` as a host answers them (#4055). Nothing here opens a picker or a
 * camera: a queued result names device media items the host put on the device, and the call gets
 * them the way it asked. A call with nothing queued is `unavailable` until the system's own picker
 * and camera are wired up (#4076).
 *
 * Only CtrlProxy's overlay registers these. It is the one Android runtime a host can hand files to.
 */
class PrototypeInjectedMediaModule
private constructor(
  override val name: String,
  override val callCapabilities: Set<String>,
  private val answered: String,
  private val lookup: (String) -> PrototypeMediaItem?,
) : PrototypePlatformModule, PrototypeScriptedResultModule {
  override val capability = "prototype_platform_${name}_v1"
  override val supportsSimulation = true
  override val events = emptyFlow<PlatformEvent>()
  override val state = MutableStateFlow(JsonObject(emptyMap())).asStateFlow()

  override fun availability() = PlatformAvailability.Ready

  override suspend fun call(call: PlatformCall): PlatformCallResult =
    failure(
      PlatformErrorCode.UNAVAILABLE,
      if (call.call == answered) "$answered has no answer queued: a host gives it one with simulate"
      else "${call.call} needs a live camera, which this runtime doesn't have",
    )

  override fun checkScripted(call: String, result: JsonElement) {
    require(call == answered) { "$call can't be answered with media" }
    val ids = requireNotNull(scriptedMediaIds(result)) { "A $call result is {media: [device media item ids]}" }
    val most = if (call == PICK) PrototypeSpecValidator.MAX_PROTOTYPE_MEDIA_ITEMS else 1
    require(ids.size in 1..most) { "A $call result names 1 to $most media items" }
    require(ids.all { lookup(it) != null }) { "A $call result names a media item that isn't here" }
  }

  override fun scripted(call: PlatformCall, result: JsonElement): PlatformCallResult {
    val items = scriptedMediaIds(result).orEmpty().map { lookup(it) }
    // A pick without maxItems takes one, and gets the item itself rather than a list of one.
    val most = (call.args["maxItems"] as? JsonPrimitive)?.intOrNull ?: 1
    val asked = (call.args["media"] as? JsonPrimitive)?.content.orEmpty()
    val refusal =
      when {
        items.isEmpty() || null in items -> "The media item queued for ${call.call} is gone"
        items.size > most ->
          "The host answered with ${items.size} files, and this ${call.call} takes at most $most"
        items.any { !matches(asked, checkNotNull(it).kind) } ->
          "The host answered with a file that isn't $asked"
        else -> null
      }
    if (refusal != null) return failure(PlatformErrorCode.PLATFORM_ERROR, refusal)
    val json = items.map { checkNotNull(it).toJson() }
    return PlatformCallResult.Success(if (most == 1) json.single() else JsonArray(json))
  }

  override fun close() = Unit

  private fun matches(asked: String, kind: PrototypeMediaKind): Boolean =
    when (asked) {
      "image",
      "images" -> kind == PrototypeMediaKind.IMAGE
      "video",
      "videos" -> kind == PrototypeMediaKind.VIDEO
      else -> kind != PrototypeMediaKind.AUDIO
    }

  private fun failure(code: PlatformErrorCode, message: String) =
    PlatformCallResult.Failure(PlatformError(code, message))

  companion object {
    private const val PICK = "mediaLibrary.pick"
    /** What lets a spec bind an image to an item: `asset: {data: "/pointer"}`. */
    const val MEDIA_ITEMS_CAPABILITY = "prototype_platform_media_items_v1"

    fun all(lookup: (String) -> PrototypeMediaItem?): List<PrototypePlatformModule> =
      listOf(
        PrototypeInjectedMediaModule("mediaLibrary", setOf(MEDIA_ITEMS_CAPABILITY), PICK, lookup),
        PrototypeInjectedMediaModule(
          "camera",
          setOf("prototype_platform_camera_capture_v1"),
          "camera.capture",
          lookup,
        ),
      )
  }
}
