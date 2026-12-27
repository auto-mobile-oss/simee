package dev.jasonpearson.automobile.protocol

import kotlin.test.*
import kotlinx.serialization.json.*
import org.junit.jupiter.api.BeforeAll
import org.junit.jupiter.api.DynamicTest
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.TestFactory

class PrototypeBundleCorpusTest {
  companion object {
    @JvmStatic
    @BeforeAll
    fun prepare() {
      // Decode once outside individual test timing; also warm the existing contract/validator.
      PrototypeBundleReader.read(PrototypeBundleCorpus.cases.first().bytes)
    }
  }

  @Test
  fun `upload assets include nested request files but skip opaque literals`() {
    val bytes =
      """
      {"id":"uploads","window":{"placement":{"type":"fullscreen"}},
       "data":{"body":{"file":{"asset":"opaque-data"}}},
       "root":{"type":"button","label":"Upload","onTap":[
         {"type":"request","method":"POST","url":"https://example.com/upload",
          "body":{"file":{"asset":"raw"},"contentType":"image/png"},
          "onSuccess":[{"type":"request","method":"POST","url":"https://example.com/upload",
            "body":{"multipart":[{"name":"photo","file":{"asset":"part"}},
              {"name":"text","value":{"value":{"file":{"asset":"opaque-part"}}}}]}}]},
         {"type":"request","method":"POST","url":"https://example.com/upload",
          "body":{"value":{"file":{"asset":"opaque-body"}}}}]}}
      """
        .trimIndent()
        .toByteArray()
    val refs = PrototypeBundleSpec.references(bytes)
    assertEquals(setOf("raw", "part"), refs.images)
    assertTrue(refs.fonts.isEmpty())
  }

  @TestFactory
  fun `reader matches every shared corpus verdict code and path`(): List<DynamicTest> =
    PrototypeBundleCorpus.cases.map { case ->
      DynamicTest.dynamicTest(case.name) {
        val result = PrototypeBundleReader.read(case.bytes)
        if (case.accepted) assertIs<PrototypeBundleReadResult.Success>(result, case.name)
        else {
          val failure = assertIs<PrototypeBundleReadResult.Rejected>(result, case.name)
          assertEquals(
            case.value.getValue("code").jsonPrimitive.content,
            failure.code.name,
            case.name,
          )
          assertEquals(case.value["path"]?.jsonPrimitive?.content, failure.path, case.name)
        }
      }
    }

  @TestFactory
  fun `export is byte identical to canonical goldens`(): List<DynamicTest> =
    PrototypeBundleCorpus.cases
      .filter { "exportInputs" in it.value }
      .map { case ->
        DynamicTest.dynamicTest(case.name) {
          val result =
            assertIs<PrototypeBundleExportResult.Success>(
              PrototypeBundleExport.export(
                PrototypeBundleCorpus.input(case.value.getValue("exportInputs").jsonObject),
              ),
            )
          assertContentEquals(case.bytes, result.bytes)
        }
      }

  @TestFactory
  fun `every truncation rejects without crashing`(): List<DynamicTest> {
    val bytes = PrototypeBundleCorpus.cases.first().bytes
    return bytes.indices.chunked(32).map { offsets ->
      DynamicTest.dynamicTest("truncate ${offsets.first()} through ${offsets.last()}") {
        for (offset in offsets) assertIs<PrototypeBundleReadResult.Rejected>(
          PrototypeBundleReader.read(bytes.copyOf(offset)),
          "offset $offset",
        )
      }
    }
  }

  @Test
  fun `media comes back by id and an export of it reads back`() {
    val case = PrototypeBundleCorpus.cases.single { it.name == "golden-media-every-kind" }
    val bundle =
      assertIs<PrototypeBundleReadResult.Success>(PrototypeBundleReader.read(case.bytes)).bundle
    assertEquals(
      mapOf(
        "m4a" to "audio/mp4",
        "mp3" to "audio/mpeg",
        "mp4" to "video/mp4",
        "ogg" to "audio/ogg",
        "vtt" to "text/vtt",
        "webm" to "video/webm",
      ),
      bundle.media.mapValues { it.value.mediaType },
    )
    assertEquals(setOf("cover", "poster"), bundle.assets.keys)
    val export =
      PrototypeBundleExport.export(
        PrototypeBundleExportInput(
          bundle.spec,
          bundle.assets::get,
          bundle.fonts::get,
          bundle.media::get,
        ),
      )
    assertContentEquals(case.bytes, assertIs<PrototypeBundleExportResult.Success>(export).bytes)
  }

  @Test
  fun `an export refuses media that is missing or not what it says`() {
    val case = PrototypeBundleCorpus.cases.single { it.name == "golden-media-video" }
    val input = PrototypeBundleCorpus.input(case.value.getValue("exportInputs").jsonObject)
    fun code(media: PrototypeMediaAsset?) =
      assertIs<PrototypeBundleExportResult.Rejected>(
          PrototypeBundleExport.export(
            PrototypeBundleExportInput(input.specBytes, input.assets, input.fonts, { media }),
          ),
        )
        .code
    assertEquals(PrototypeBundleErrorCode.asset_missing, code(null))
    val text = PrototypeContent.of("WEBVTT".toByteArray())
    assertEquals(
      PrototypeBundleErrorCode.asset_type_mismatch,
      code(PrototypeMediaAsset("video/mp4", text)),
    )
  }

  @Test
  fun `media over its total is refused though every file fits`() {
    val half = PrototypeContent.of(ByteArray(PrototypeMediaContract.maxAssetBytes("video/mp4")))
    fun name(digit: String) = "media/${digit.repeat(64)}.mp4"
    val bytes =
      PrototypeBundleZipWriter.write(
        linkedMapOf(
          name("0") to half,
          name("1") to half,
          name("2") to PrototypeContent.of(ByteArray(1)),
        ),
      )
    val result = assertIs<PrototypeBundleReadResult.Rejected>(PrototypeBundleReader.read(bytes))
    assertEquals(PrototypeBundleErrorCode.expanded_too_large, result.code)
    assertEquals(name("2"), result.path)
  }

  @Test
  fun `error vocabulary and limits match transport contract`() {
    val root = PrototypeBundleCorpus.root
    assertEquals(
      root.getValue("errorCodes").jsonArray.map { it.jsonPrimitive.content },
      PrototypeBundleErrorCode.entries.map { it.name },
    )
    val caps = root.getValue("caps").jsonObject.mapValues { it.value.jsonPrimitive.int }
    assertEquals(
      mapOf(
        "entries" to PrototypeBundleLimits.MAX_ENTRIES,
        "plainEntries" to PrototypeBundleLimits.MAX_PLAIN_ENTRIES,
        "mediaEntries" to PrototypeBundleLimits.MAX_MEDIA_ENTRIES,
        "spec" to PrototypeBundleLimits.MAX_SPEC_BYTES,
        "manifest" to PrototypeBundleLimits.MAX_MANIFEST_BYTES,
        "mediaFile" to PrototypeMediaContract.maxAssetBytes("video/mp4"),
        "captions" to PrototypeMediaContract.maxAssetBytes("text/vtt"),
        "mediaTotal" to PrototypeBundleLimits.MAX_MEDIA_TOTAL_BYTES,
        "expanded" to PrototypeBundleLimits.MAX_EXPANDED_BYTES,
        "compressed" to PrototypeBundleLimits.MAX_COMPRESSED_BYTES,
        "ratio" to PrototypeBundleLimits.MAX_RATIO,
      ),
      caps,
    )
  }
}
