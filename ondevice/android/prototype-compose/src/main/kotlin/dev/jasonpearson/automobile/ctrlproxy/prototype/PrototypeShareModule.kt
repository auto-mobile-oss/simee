package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypePlatformCalls
import dev.jasonpearson.automobile.protocol.PrototypePlatformReport
import dev.jasonpearson.automobile.protocol.PrototypeShare
import dev.jasonpearson.automobile.protocol.PrototypeShareResolution
import dev.jasonpearson.automobile.prototype.PlatformAvailability
import dev.jasonpearson.automobile.prototype.PlatformCall
import dev.jasonpearson.automobile.prototype.PlatformCallResult
import dev.jasonpearson.automobile.prototype.PlatformError
import dev.jasonpearson.automobile.prototype.PlatformErrorCode
import dev.jasonpearson.automobile.prototype.PlatformEvent
import dev.jasonpearson.automobile.prototype.PrototypePlatformModule
import kotlinx.coroutines.CancellationException
import kotlinx.coroutines.CoroutineDispatcher
import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Dispatchers
import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.flow.emptyFlow
import kotlinx.coroutines.withContext
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.JsonElement
import kotlinx.serialization.json.JsonObject
import kotlinx.serialization.json.JsonPrimitive
import kotlinx.serialization.json.buildJsonObject
import kotlinx.serialization.json.put
import kotlinx.serialization.json.putJsonObject

// None of these are data classes: a generated toString would put what is shared into a log line.

/** One file or image handed to the share sheet. */
class PrototypeShareStream(val name: String, val mimeType: String, val bytes: ByteArray)

/** Everything one `share.open` hands to the share sheet. */
class PrototypeShareContent(
  val text: String? = null,
  val url: String? = null,
  val subject: String? = null,
  val streams: List<PrototypeShareStream> = emptyList(),
)

/** How a share sheet ended. */
sealed interface PrototypeShareOutcome {
  /** The user chose a target. [target] is its package, or null when the system doesn't name it. */
  data class Shared(val target: String?) : PrototypeShareOutcome

  /** The sheet closed and no target was chosen. */
  data object Cancelled : PrototypeShareOutcome

  /** Another sheet is up. */
  data object Busy : PrototypeShareOutcome

  /** The system did not open a sheet. */
  data object Unavailable : PrototypeShareOutcome

  /** The files to share could not be prepared. */
  data object Failed : PrototypeShareOutcome
}

/** Shows one system share sheet and waits for it. Cancelling the call closes the sheet. */
fun interface PrototypeShareSheet {
  suspend fun open(content: PrototypeShareContent): PrototypeShareOutcome
}

/**
 * `share.open` (#4090). The registered instance is a template; each runtime gets its own [session],
 * which reads that prototype's assets. The call is `sensitive`: messages are fixed text or name an
 * argument, never its value, and nothing here logs.
 */
class PrototypeShareModule
internal constructor(private val sheet: PrototypeShareSheet, private val io: CoroutineDispatcher) :
  PrototypePlatformModule,
  PrototypePerRuntimeModule,
  PrototypeAssetAwareModule,
  PrototypePlatformModeSource {
  constructor(sheet: PrototypeShareSheet) : this(sheet, Dispatchers.IO)

  companion object {
    const val CAPABILITY = "prototype_platform_share_v1"
    const val CONTACT_MIME_TYPE = "text/x-vcard"
  }

  override val name = "share"
  override val capability = CAPABILITY
  override val supportsSimulation = true
  override val platformMode = PrototypePlatformReport.Mode.REAL
  override val events = emptyFlow<PlatformEvent>()
  override val state = MutableStateFlow(JsonObject(emptyMap())).asStateFlow()

  @Volatile private var assets: PrototypeAssetSource? = null

  override fun session(scope: CoroutineScope): PrototypePlatformModule =
    PrototypeShareModule(sheet, io)

  override fun useAssets(source: PrototypeAssetSource?) {
    assets = source
  }

  override fun availability() = PlatformAvailability.Ready

  override suspend fun call(call: PlatformCall): PlatformCallResult {
    if (call.call != "share.open") return failure(PlatformErrorCode.UNSUPPORTED, "Unknown call")
    PrototypePlatformCalls.argumentsError(call.call, call.args)?.let {
      return failure(PlatformErrorCode.INVALID_ARGS, it.message)
    }
    return try {
      share(call.args)
    } catch (cancelled: CancellationException) {
      throw cancelled
    } catch (@Suppress("TooGenericExceptionCaught", "SwallowedException") error: Exception) {
      // The dispatcher logs what a module throws, and a message here can name a shared file.
      failure(PlatformErrorCode.PLATFORM_ERROR, "The share sheet failed")
    }
  }

  private suspend fun share(args: JsonObject): PlatformCallResult {
    val inventory = withContext(io) { inventory(args) }
    val content =
      when (val resolved = resolve(args, inventory, outcome = null)) {
        is PrototypeShareResolution.Failure ->
          return failure(PlatformErrorCode.INVALID_ARGS, resolved.error.message)
        is PrototypeShareResolution.Resolved ->
          withContext(io) { content(resolved.payload) }
            ?: return failure(
              PlatformErrorCode.PLATFORM_ERROR,
              "A shared asset could not be read",
            )
      }
    return when (val outcome = sheet.open(content)) {
      is PrototypeShareOutcome.Shared ->
        when (val done = resolve(args, inventory, outcome)) {
          is PrototypeShareResolution.Resolved -> PlatformCallResult.Success(done.summary)
          is PrototypeShareResolution.Failure ->
            failure(PlatformErrorCode.INVALID_ARGS, done.error.message)
        }
      PrototypeShareOutcome.Cancelled ->
        failure(PlatformErrorCode.CANCELLED, "The share sheet was closed without sharing")
      PrototypeShareOutcome.Busy ->
        failure(PlatformErrorCode.TOO_MANY_IN_FLIGHT, "A share sheet is already open")
      PrototypeShareOutcome.Unavailable ->
        failure(PlatformErrorCode.UNAVAILABLE, "The share sheet could not open")
      PrototypeShareOutcome.Failed ->
        failure(PlatformErrorCode.PLATFORM_ERROR, "The files to share could not be prepared")
    }
  }

  private fun resolve(
    args: JsonObject,
    inventory: JsonObject,
    outcome: PrototypeShareOutcome.Shared?,
  ): PrototypeShareResolution =
    PrototypeShare.resolveBoundShare(
      args,
      buildJsonObject {
        put("assets", inventory)
        if (outcome != null) {
          put("outcome", "shared")
          outcome.target?.let { put("target", it) }
        }
      },
    )

  /** The size of each asset [args] name; one the prototype doesn't have is left out. */
  private fun inventory(args: JsonObject): JsonObject {
    val ids =
      (args["images"] as? JsonArray).orEmpty().map(::assetId) +
        (args["files"] as? JsonArray).orEmpty().map { assetId((it as? JsonObject)?.get("asset")) }
    return buildJsonObject {
      for (id in ids.filterNotNull().distinct()) {
        assets?.lookup(id)?.let { putJsonObject(id) { put("bytes", it.byteCount) } }
      }
    }
  }

  private fun assetId(value: JsonElement?): String? =
    text((value as? JsonObject)?.get("asset") ?: value)

  private fun text(value: JsonElement?): String? =
    (value as? JsonPrimitive)?.takeIf { it.isString }?.content

  /** Null when an asset went away after its size was read. */
  private fun content(payload: JsonObject): PrototypeShareContent? {
    val streams = mutableListOf<PrototypeShareStream>()
    (payload["images"] as? JsonArray).orEmpty().forEachIndexed { index, value ->
      val id = text(value) ?: return null
      val bytes = assets?.read(id) ?: return null
      val type = shareImageType(bytes, assets?.lookup(id)?.mimeType)
      streams += PrototypeShareStream("image-${index + 1}${type.extension}", type.mimeType, bytes)
    }
    for (value in (payload["files"] as? JsonArray).orEmpty()) {
      val file = value as? JsonObject ?: return null
      val bytes = text(file["asset"])?.let { assets?.read(it) } ?: return null
      streams +=
        PrototypeShareStream(
          text(file["name"]) ?: return null,
          text(file["mimeType"]) ?: return null,
          bytes,
        )
    }
    text(payload["vCard"])?.let {
      streams += PrototypeShareStream("contact.vcf", CONTACT_MIME_TYPE, it.toByteArray())
    }
    return PrototypeShareContent(
      text(payload["text"]),
      text(payload["url"]),
      text(payload["subject"]),
      streams,
    )
  }

  // Sheets belong to calls, which the runtime cancels; the module holds nothing open.
  override fun close() = Unit

  private fun failure(code: PlatformErrorCode, message: String) =
    PlatformCallResult.Failure(PlatformError(code, message))
}

internal class PrototypeShareImageType(val mimeType: String, val extension: String)

/**
 * An image's type from its first bytes, since an embedded asset has no declared type. [declared] is
 * used for an image format this doesn't know.
 */
internal fun shareImageType(bytes: ByteArray, declared: String?): PrototypeShareImageType {
  fun at(offset: Int, magic: String) =
    bytes.size >= offset + magic.length &&
      magic.indices.all { (bytes[offset + it].toInt() and 0xFF) == magic[it].code }
  return when {
    at(0, "\u0089PNG") -> PrototypeShareImageType("image/png", ".png")
    at(0, "\u00FF\u00D8\u00FF") -> PrototypeShareImageType("image/jpeg", ".jpg")
    at(0, "GIF8") -> PrototypeShareImageType("image/gif", ".gif")
    at(0, "RIFF") && at(8, "WEBP") -> PrototypeShareImageType("image/webp", ".webp")
    else -> PrototypeShareImageType(declared?.takeIf { it.startsWith("image/") } ?: "image/*", "")
  }
}
