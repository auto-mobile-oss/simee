package dev.jasonpearson.automobile.protocol

import dev.jasonpearson.automobile.protocol.PrototypeBundleErrorCode.*
import dev.jasonpearson.automobile.protocol.PrototypeBundleManifestCodec.file
import dev.jasonpearson.automobile.protocol.PrototypeBundleManifestCodec.matchesType
import dev.jasonpearson.automobile.protocol.PrototypeBundleManifestCodec.parse
import dev.jasonpearson.automobile.protocol.PrototypeBundleManifestCodec.sha
import dev.jasonpearson.automobile.protocol.PrototypeBundleManifestCodec.validId
import kotlinx.serialization.json.*

data class PrototypeBundleExportInput(
  val specBytes: ByteArray,
  val assets: (String) -> PrototypeBundleAsset?,
  val fonts: (String) -> PrototypeBundleAsset?,
  val media: (String) -> PrototypeMediaAsset? = { null },
)

object PrototypeBundleExport {
  fun export(input: PrototypeBundleExportInput): PrototypeBundleExportResult =
    try {
      val bytes = PrototypeBundleZipWriter.write(canonicalFiles(input))
      bundleRequire(bytes.size <= PrototypeBundleLimits.MAX_COMPRESSED_BYTES, archive_too_large)
      PrototypeBundleExportResult.Success(bytes)
    } catch (error: PrototypeBundleFailure) {
      PrototypeBundleExportResult.Rejected(error.code, error.path)
    } catch (_: Exception) {
      // A caller-owned asset lookup may fail; no partial bytes escape this boundary.
      PrototypeBundleExportResult.Rejected(asset_missing)
    }

  internal fun canonicalFiles(
    input: PrototypeBundleExportInput,
    requires: List<String>? = null,
  ): Map<String, PrototypeContent> {
    bundleRequire(
      input.specBytes.size <= PrototypeBundleLimits.MAX_SPEC_BYTES,
      entry_too_large,
      "spec.json",
    )
    val refs = PrototypeBundleSpec.references(input.specBytes)
    val files = linkedMapOf<String, PrototypeContent>()
    val assets = collect(refs.images, input.assets, false, files)
    val fonts = collect(refs.fonts, input.fonts, true, files)
    val media = collectMedia(refs.media, input.media, files)
    val ids = assets.map { it.id }.toMutableSet()
    for (other in fonts + media) bundleRequire(ids.add(other.id), manifest_invalid, other.id)
    val manifest = buildJsonObject {
      put("bundleFormatVersion", if (media.isEmpty()) 1 else 2)
      put("specSha256", sha(input.specBytes))
      put("assets", JsonArray(assets.map { it.json() }))
      put("fonts", JsonArray(fonts.map { it.json() }))
      if (media.isNotEmpty()) put("media", JsonArray(media.map { it.json() }))
      put(
        "requires",
        JsonArray(
          (requires ?: PrototypeBundleCapabilities.required(refs)).map(::JsonPrimitive),
        ),
      )
    }
    val manifestBytes = encode(manifest).toByteArray(Charsets.UTF_8)
    bundleRequire(
      manifestBytes.size <= PrototypeBundleLimits.MAX_MANIFEST_BYTES,
      entry_too_large,
      "bundle.json",
    )
    parse(manifestBytes)
    val result =
      linkedMapOf(
        "bundle.json" to PrototypeContent.of(manifestBytes),
        "spec.json" to PrototypeContent.of(input.specBytes),
      )
    for (path in files.keys.sorted()) result[path] = files.getValue(path)
    val (stored, plain) = result.entries.partition { PrototypeBundleLimits.isMedia(it.key) }
    bundleRequire(
      plain.size <= PrototypeBundleLimits.MAX_PLAIN_ENTRIES &&
        stored.size <= PrototypeBundleLimits.MAX_MEDIA_ENTRIES,
      too_many_entries,
    )
    bundleRequire(
      plain.sumOf { it.value.size } <= PrototypeBundleLimits.MAX_PLAIN_BYTES &&
        stored.sumOf { it.value.size } <= PrototypeBundleLimits.MAX_MEDIA_TOTAL_BYTES,
      expanded_too_large,
    )
    return result
  }

  private fun collect(
    ids: Set<String>,
    lookup: (String) -> PrototypeBundleAsset?,
    font: Boolean,
    files: MutableMap<String, PrototypeContent>,
  ): List<PrototypeBundleManifestAsset> =
    ids.sorted().map { id ->
      val asset = lookup(id) ?: throw PrototypeBundleFailure(asset_missing, id)
      bundleRequire(validId(id), manifest_invalid, id)
      bundleRequire(
        asset.mediaType != "application/vnd.automobile.agsl",
        custom_shaders_unsupported,
        id,
      )
      bundleRequire(
        asset.mediaType.startsWith("font/") == font && matchesType(asset.mediaType, asset.bytes),
        asset_type_mismatch,
        id,
      )
      val cap =
        if (font) PrototypeAssetContract.MAX_PROTOTYPE_FONT_ASSET_BYTES
        else PrototypeAssetContract.MAX_PROTOTYPE_ASSET_BYTES
      bundleRequire(asset.bytes.size <= cap, entry_too_large, id)
      val sha = sha(asset.bytes)
      val file = file(asset.mediaType, sha)
      files[file] = PrototypeContent.of(asset.bytes)
      PrototypeBundleManifestAsset(id, file, sha, asset.mediaType)
    }

  private fun collectMedia(
    ids: Set<String>,
    lookup: (String) -> PrototypeMediaAsset?,
    files: MutableMap<String, PrototypeContent>,
  ): List<PrototypeBundleManifestAsset> =
    ids.sorted().map { id ->
      val asset = lookup(id) ?: throw PrototypeBundleFailure(asset_missing, id)
      bundleRequire(validId(id), manifest_invalid, id)
      bundleRequire(
        PrototypeMediaContract.matches(asset.mediaType, asset.content),
        asset_type_mismatch,
        id,
      )
      bundleRequire(
        asset.content.size <= PrototypeMediaContract.maxAssetBytes(asset.mediaType),
        entry_too_large,
        id,
      )
      val sha = asset.content.sha256()
      val file = file(asset.mediaType, sha)
      files[file] = asset.content
      PrototypeBundleManifestAsset(id, file, sha, asset.mediaType)
    }

  // Match JSON.stringify for lone surrogates, preserving UTF-16 identity and insertion order.
  private fun encode(value: JsonElement): String =
    when (value) {
      is JsonObject ->
        value.entries.joinToString(",", "{", "}") { (key, child) ->
          "${PrototypeSpecInput.canonicalString(key)}:${encode(child)}"
        }
      is JsonArray -> value.joinToString(",", "[", "]", transform = ::encode)
      is JsonPrimitive ->
        if (value.isString) PrototypeSpecInput.canonicalString(value.content) else value.toString()
    }
}
