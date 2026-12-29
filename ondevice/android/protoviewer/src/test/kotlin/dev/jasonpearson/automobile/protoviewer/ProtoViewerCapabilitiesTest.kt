package dev.jasonpearson.automobile.protoviewer

import dev.jasonpearson.automobile.ctrlproxy.prototype.SavedPrototypeSaveRequest
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import java.io.File
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.BeforeClass
import org.junit.Test

class ProtoViewerCapabilitiesTest {
  companion object {
    private lateinit var locationSpec: String
    private lateinit var biometricSpec: String
    private lateinit var permissionsSpec: String
    private lateinit var mapSpec: String

    @JvmStatic
    @BeforeClass
    fun loadFixture() {
      locationSpec =
        generateSequence(File(System.getProperty("user.dir") ?: ".").absoluteFile) { it.parentFile }
          .map { File(it, "test/fixtures/prototype-spec/valid/location-block-minimal.json") }
          .first { it.isFile }
          .readText()
      biometricSpec =
        generateSequence(File(System.getProperty("user.dir") ?: ".").absoluteFile) { it.parentFile }
          .map { File(it, "test/fixtures/prototype-spec/valid/platform-biometric.json") }
          .first { it.isFile }
          .readText()
      permissionsSpec =
        generateSequence(File(System.getProperty("user.dir") ?: ".").absoluteFile) { it.parentFile }
          .map { File(it, "test/fixtures/prototype-spec/valid/platform-permissions-request.json") }
          .first { it.isFile }
          .readText()
      mapSpec =
        generateSequence(File(System.getProperty("user.dir") ?: ".").absoluteFile) { it.parentFile }
          .map { File(it, "test/fixtures/prototype-spec/valid/map-node.json") }
          .first { it.isFile }
          .readText()
      Fixtures.spec
    }
  }

  @Test
  fun reportedCapabilitiesAcceptSecureStorage() {
    val input =
      """{"id":"vault","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["secureStorage"]},"state":{"token":"","count":0},"storage":{"version":1,"keys":["state:count"],"secure":["state:token"]},"root":{"type":"text","text":"Vault"}}"""
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertTrue("prototype_platform_secureStorage_v1" in capabilities)
    assertTrue(
      PrototypeSpecValidator.validate(input, capabilities, library = true)
        is PrototypeSpecValidation.Success,
    )
  }

  /** The privacy policy says ProtoViewer has no code that takes pictures or records sound. */
  @Test
  fun nothingThatTakesOrPicksMediaIsAdvertised() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    val media = listOf("camera", "mediaLibrary", "media_items", "audioRecorder")
    assertEquals(
      emptyList<String>(),
      capabilities.filter { name -> media.any { name.startsWith("prototype_platform_$it") } },
    )
  }

  /** Voice notes (#4055) are for CtrlProxy and stamped apps: ProtoViewer doesn't link the recorder. */
  @Test
  fun aVoiceNoteIsRefusedAndTheRecorderIsNotLinked() {
    val spec =
      generateSequence(File(System.getProperty("user.dir") ?: ".").absoluteFile) { it.parentFile }
        .map { File(it, "test/fixtures/prototype-spec/valid/platform-audio-recorder.json") }
        .first { it.isFile }
        .readText()
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    val refused = PrototypeSpecValidator.validate(spec, capabilities, library = true)
    assertTrue(refused.toString(), refused is PrototypeSpecValidation.Failure)
    assertTrue(refused.toString(), "audioRecorder" in refused.toString())
    val recorder = "dev.jasonpearson.automobile.ctrlproxy.prototype.PrototypeAudioRecorderModule"
    assertThrows(ClassNotFoundException::class.java) { Class.forName(recorder) }
  }

  @Test
  fun reportedCapabilitiesAcceptPermissionsAndAdvertiseNotifications() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertTrue("prototype_platform_permissions_v1" in capabilities)
    assertTrue("prototype_platform_notifications_v1" in capabilities)
    assertTrue(
      PrototypeSpecValidator.validate(permissionsSpec, capabilities, library = true)
        is PrototypeSpecValidation.Success,
    )
  }

  @Test
  fun reportedCapabilitiesAcceptLocationSpecAndLibraryRequirements() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertTrue(
      PrototypeSpecValidator.validate(locationSpec, capabilities, library = true)
        is PrototypeSpecValidation.Success,
    )
    val repository =
      DirectoryLibraryRepository(
        FakeSavedStore(),
        FakeLibraryFiles(),
        LibraryStorage(FakePrototypeStorage()),
        IdGenerator { FIRST },
        LibraryClock { 42 },
      )
    val request =
      SavedPrototypeSaveRequest("location-block-minimal", "Nearby", locationSpec, emptyList())
    val added = repository.add(request, LibrarySource.mcp, listOf("prototype_platform_location_v1"))
    assertTrue(added.toString(), added is LibraryResult.Success)
    val loaded = repository.get(FIRST)
    assertTrue(loaded.toString(), loaded is LibraryResult.Success)
  }

  @Test
  fun reportedCapabilitiesAcceptBiometricSpec() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertTrue("prototype_platform_biometric_v1" in capabilities)
    assertTrue(
      PrototypeSpecValidator.validate(biometricSpec, capabilities, library = true)
        is PrototypeSpecValidation.Success,
    )
  }

  @Test
  fun shareIsNotReportedBecauseALibrarySpecMayNotCallIt() {
    val input =
      """{"id":"share","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["share"]},"root":{"type":"button","label":"Share","onTap":[{"type":"platform","call":"share.open","args":{"text":{"value":"Hi"}}}]}}"""
    assertFalse("prototype_platform_share_v1" in protoViewerMcpAbout(42, "test").capabilities)
    assertTrue(PrototypeSpecValidator.validate(input) is PrototypeSpecValidation.Success)
    val refused = PrototypeSpecValidator.validate(input, library = true)
    assertEquals(
      "Sensitive platform call share.open is unavailable in a library",
      (refused as PrototypeSpecValidation.Failure).error.message,
    )
  }

  @Test
  fun reportedCapabilitiesIncludeRegisteredLocationModule() {
    val about = protoViewerMcpAbout(42, "test")
    assertEquals(42L, about.versionCode)
    assertEquals("test", about.versionName)
    assertTrue("prototype_platform_location_v1" in about.capabilities)
  }

  private val mapCapabilities =
    setOf("prototype_platform_map_v1", "prototype_platform_map_maplibre_v1")

  private fun mapSpec(backend: String): String =
    mapSpec.replace("\"type\": \"map\"", "\"type\": \"map\", \"backend\": \"$backend\"").also {
      assertTrue(it != mapSpec)
    }

  private fun refusal(spec: String, capabilities: Set<String>): String? =
    (PrototypeSpecValidator.validate(spec, capabilities, library = true)
        as? PrototypeSpecValidation.Failure)
      ?.error
      ?.message

  @Test
  fun reportedCapabilitiesAcceptAMapWithTheMapLibreBackendAndNoOther() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertTrue(capabilities.containsAll(mapCapabilities))
    assertEquals(null, refusal(mapSpec, capabilities))
    assertEquals(null, refusal(mapSpec("maplibre"), capabilities))
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_google_v1",
      refusal(mapSpec("google"), capabilities),
    )
  }

  @Test
  fun videoIsForOtherAppsAndIsRefusedHere() {
    // docs/protoviewer/privacy.md: a prototype here has a description, images and fonts.
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertEquals(
      emptyList<String>(),
      capabilities.filter { it.startsWith("prototype_platform_media") },
    )
    val video =
      """{"id":"clip","window":{"placement":{"type":"fullscreen"}},"requires":{"platform":["media"]},"root":{"type":"videoPlayer","id":"clip","source":{"asset":"clip"}}}"""
    assertEquals(
      "Unsupported capabilities: prototype_platform_media_v1",
      refusal(video, capabilities),
    )
    assertEquals(null, refusal(video, capabilities + "prototype_platform_media_v1"))
  }

  @Test
  fun aHostWithoutTheMapModuleRefusesAMapWithTheReasonItGivesToday() {
    val without = protoViewerMcpAbout(42, "test").capabilities - mapCapabilities
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_v1",
      refusal(mapSpec, without),
    )
  }
}
