package dev.jasonpearson.automobile.protocol

import dev.jasonpearson.automobile.protocol.PrototypeBundleErrorCode.*
import java.security.MessageDigest
import kotlinx.serialization.json.*

internal data class PrototypeBundleManifestAsset(
  val id: String,
  val file: String,
  val sha256: String,
  val mediaType: String,
) {
  fun json(): JsonObject = buildJsonObject {
    put("id", id)
    put("file", file)
    put("sha256", sha256)
    put("mediaType", mediaType)
  }
}

internal data class PrototypeBundleManifest(
  val specSha256: String,
  val assets: List<PrototypeBundleManifestAsset>,
  val fonts: List<PrototypeBundleManifestAsset>,
  val requires: List<String>,
  val media: List<PrototypeBundleManifestAsset>,
)

/** What a manifest list holds: its key and folder, and the codes its problems have. */
internal enum class PrototypeBundleGroup(val folder: String) {
  ASSETS("assets"),
  FONTS("fonts"),
  MEDIA("media");

  companion object {
    fun of(mediaType: String): PrototypeBundleGroup =
      when {
        mediaType in PrototypeMediaContract.MIME_TYPES -> MEDIA
        mediaType.startsWith("font/") -> FONTS
        else -> ASSETS
      }
  }
}

internal object PrototypeBundleManifestCodec {
  private val shaPattern = Regex("[0-9a-f]{64}")
  private val capabilityPattern = Regex("[a-z][A-Za-z0-9_]*")
  // AGSL is deliberately excluded; records rejects it explicitly before this allowlist.
  private val extensions =
    mapOf(
      "image/png" to "png",
      "image/jpeg" to "jpg",
      "image/webp" to "webp",
      "font/ttf" to "ttf",
      "font/otf" to "otf",
      "video/mp4" to "mp4",
      "video/webm" to "webm",
      "audio/mp4" to "m4a",
      "audio/mpeg" to "mp3",
      "audio/ogg" to "ogg",
      "text/vtt" to "vtt",
    )
  private val plainKeys = setOf("bundleFormatVersion", "specSha256", "assets", "fonts", "requires")

  fun sha(bytes: ByteArray): String =
    MessageDigest.getInstance("SHA-256").digest(bytes).joinToString("") {
      "%02x".format(java.util.Locale.ROOT, it)
    }

  fun validId(id: String): Boolean =
    id.isNotEmpty() &&
      id.length <= PrototypeAssetContract.MAX_PROTOTYPE_ASSET_ID_LENGTH &&
      !PrototypeAssetContract.isMediaId(id)

  fun file(type: String, sha: String) =
    "${PrototypeBundleGroup.of(type).folder}/$sha.${extensions.getValue(type)}"

  fun parse(bytes: ByteArray): PrototypeBundleManifest {
    val root = PrototypeBundleJson.parse(bytes, manifest_invalid, "bundle.json") as? JsonObject
    val version =
      (root?.get("bundleFormatVersion") as? JsonPrimitive)?.takeUnless { it.isString }?.doubleOrNull
    // Version 2 is version 1 with media, so a bundle without media still opens in an older reader.
    val keys =
      when (version) {
        1.0 -> plainKeys
        2.0 -> plainKeys + "media"
        else -> null
      }
    bundleRequire(root != null && root.keys == keys, manifest_invalid, "bundle.json")
    val obj = checkNotNull(root)
    val listed = obj["media"]
    bundleRequire(
      shaPattern.matches(text(obj["specSha256"]).orEmpty()) &&
        (listed == null || (listed as? JsonArray)?.isNotEmpty() == true),
      manifest_invalid,
      "bundle.json",
    )
    val assets = records(obj["assets"], media = false)
    val fonts = records(obj["fonts"], media = false)
    val media = listed?.let { records(it, media = true) }.orEmpty()
    val requires = obj["requires"] as? JsonArray
    bundleRequire(
      requires != null && requires.all { text(it)?.let(capabilityPattern::matches) == true },
      requires_invalid,
      "bundle.json",
    )
    val names = checkNotNull(requires).map { checkNotNull(text(it)) }
    bundleRequire(names.zipWithNext().all { (a, b) -> a < b }, requires_invalid, "bundle.json")
    val ids = HashSet<String>()
    val groups =
      listOf(
        assets to PrototypeBundleGroup.ASSETS,
        fonts to PrototypeBundleGroup.FONTS,
        media to PrototypeBundleGroup.MEDIA,
      )
    for ((entries, group) in groups) for (entry in entries) {
      bundleRequire(ids.add(entry.id), manifest_invalid, entry.id)
      bundleRequire(
        PrototypeBundleGroup.of(entry.mediaType) == group,
        manifest_invalid,
        entry.file,
      )
      bundleRequire(entry.file == file(entry.mediaType, entry.sha256), manifest_invalid, entry.file)
    }
    return PrototypeBundleManifest(
      checkNotNull(text(obj["specSha256"])),
      assets,
      fonts,
      names,
      media,
    )
  }

  /** A list's records; [media] says which kind of type it holds. */
  private fun records(value: JsonElement?, media: Boolean): List<PrototypeBundleManifestAsset> {
    bundleRequire(value is JsonArray, manifest_invalid, "bundle.json")
    return (value as JsonArray).map {
      val record = it as? JsonObject
      bundleRequire(
        record != null && record.keys == setOf("id", "file", "sha256", "mediaType"),
        manifest_invalid,
        "bundle.json",
      )
      val obj = checkNotNull(record)
      val id = text(obj["id"])
      val file = text(obj["file"])
      val sha = text(obj["sha256"])
      val type = text(obj["mediaType"])
      bundleRequire(
        type != "application/vnd.automobile.agsl",
        custom_shaders_unsupported,
        "bundle.json",
      )
      bundleRequire(
        id != null &&
          validId(id) &&
          file != null &&
          sha != null &&
          shaPattern.matches(sha) &&
          type in extensions &&
          (type in PrototypeMediaContract.MIME_TYPES) == media,
        manifest_invalid,
        "bundle.json",
      )
      PrototypeBundleManifestAsset(
        checkNotNull(id),
        checkNotNull(file),
        checkNotNull(sha),
        checkNotNull(type),
      )
    }
  }

  internal fun text(value: JsonElement?): String? =
    (value as? JsonPrimitive)?.takeIf { it.isString }?.content

  fun matchesType(type: String, bytes: ByteArray): Boolean {
    fun prefix(vararg values: Int) =
      bytes.size >= values.size && values.indices.all { bytes[it].toInt() and 255 == values[it] }
    fun tag(at: Int, value: String) =
      bytes.size >= at + value.length &&
        bytes.copyOfRange(at, at + value.length).toString(Charsets.US_ASCII) == value
    return when (type) {
      "image/png" -> prefix(137, 80, 78, 71, 13, 10, 26, 10)
      "image/jpeg" -> prefix(255, 216, 255)
      "image/webp" -> tag(0, "RIFF") && tag(8, "WEBP")
      "font/ttf" -> prefix(0, 1, 0, 0) || tag(0, "true")
      "font/otf" -> tag(0, "OTTO")
      else -> false
    }
  }
}
