package dev.jasonpearson.automobile.protocol

import dev.jasonpearson.automobile.protocol.PrototypeBundleErrorCode.*
import dev.jasonpearson.automobile.protocol.PrototypeBundleManifestCodec.matchesType
import dev.jasonpearson.automobile.protocol.PrototypeBundleManifestCodec.sha

object PrototypeBundleReader {
  fun read(bytes: ByteArray): PrototypeBundleReadResult =
    try {
      val files = PrototypeBundleZipReader.read(bytes)
      val manifestBytes =
        files["bundle.json"]?.bytes()
          ?: throw PrototypeBundleFailure(manifest_invalid, "bundle.json")
      val manifest = PrototypeBundleManifestCodec.parse(manifestBytes)
      val spec =
        files["spec.json"]?.bytes() ?: throw PrototypeBundleFailure(spec_invalid_json, "spec.json")
      val hash = sha(spec)
      bundleRequire(hash == manifest.specSha256, spec_sha_mismatch, "spec.json")
      val refs = PrototypeBundleSpec.references(spec)
      fun plain(
        entries: List<PrototypeBundleManifestAsset>,
        ids: Set<String>,
        code: PrototypeBundleErrorCode,
      ) =
        assetMap(entries, files, ids, code) { type, content ->
          val bytes = content.bytes()
          PrototypeBundleAsset(type, bytes).takeIf { matchesType(type, bytes) }
        }
      val assets = plain(manifest.assets, refs.images, asset_missing)
      val fonts = plain(manifest.fonts, refs.fonts, font_missing)
      val media =
        assetMap(manifest.media, files, refs.media, asset_missing) { type, content ->
          PrototypeMediaAsset(type, content).takeIf {
            PrototypeMediaContract.matches(type, content)
          }
        }
      val listed = (manifest.assets + manifest.fonts + manifest.media).map { it.file }.toSet()
      for (path in files.keys) bundleRequire(
        path == "bundle.json" || path == "spec.json" || path in listed,
        manifest_entry_missing,
        path,
      )
      PrototypeBundleReadResult.Success(
        PrototypeBundle(spec, hash, assets, fonts, manifest.requires, media),
      )
    } catch (error: PrototypeBundleFailure) {
      PrototypeBundleReadResult.Rejected(error.code, error.path)
    }

  /** Checks each record's file; [asset] is null for bytes that are not the type they claim. */
  private fun <T : Any> assetMap(
    entries: List<PrototypeBundleManifestAsset>,
    files: Map<String, PrototypeContent>,
    references: Set<String>,
    missing: PrototypeBundleErrorCode,
    asset: (String, PrototypeContent) -> T?,
  ): Map<String, T> {
    val result = linkedMapOf<String, T>()
    for (entry in entries) {
      val content =
        files[entry.file] ?: throw PrototypeBundleFailure(manifest_entry_missing, entry.file)
      bundleRequire(content.sha256() == entry.sha256, sha256_mismatch, entry.file)
      val value =
        asset(entry.mediaType, content)
          ?: throw PrototypeBundleFailure(asset_type_mismatch, entry.file)
      bundleRequire(entry.id in references, unreferenced_asset, entry.id)
      result[entry.id] = value
    }
    for (id in references) bundleRequire(id in result, missing, id)
    return result
  }
}
