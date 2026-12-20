package dev.jasonpearson.automobile.protoviewer

import dev.jasonpearson.automobile.ctrlproxy.prototype.SavedPrototypeSaveRequest
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import java.io.File
import org.junit.Assert.assertEquals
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

  @Test
  fun reportedCapabilitiesAcceptPermissionsWithoutAdvertisingNotifications() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertTrue("prototype_platform_permissions_v1" in capabilities)
    assertTrue("prototype_platform_notifications_v1" !in capabilities)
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
  fun reportedCapabilitiesIncludeRegisteredLocationModule() {
    val about = protoViewerMcpAbout(42, "test")
    assertEquals(42L, about.versionCode)
    assertEquals("test", about.versionName)
    assertTrue("prototype_platform_location_v1" in about.capabilities)
  }

  private val mapCapabilities = setOf("prototype_platform_map_v1", "prototype_platform_map_maplibre_v1")

  @Test
  fun reportedCapabilitiesAcceptMapSpecWithTheMapLibreBackend() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    assertTrue(capabilities.containsAll(mapCapabilities))
    assertTrue("prototype_platform_map_google_v1" !in capabilities)
    val maplibre = mapSpec.replace("\"mapStyle\": \"streets\"", "\"mapStyle\": \"streets\", \"backend\": \"maplibre\"")
    assertTrue(maplibre != mapSpec)
    for (spec in listOf(mapSpec, maplibre)) {
      assertTrue(
        PrototypeSpecValidator.validate(spec, capabilities, library = true)
          is PrototypeSpecValidation.Success,
      )
    }
  }

  @Test
  fun aHostWithoutTheMapModuleRefusesMapSpecWithTheReasonItGivesToday() {
    val without = protoViewerMcpAbout(42, "test").capabilities - mapCapabilities
    val refused = PrototypeSpecValidator.validate(mapSpec, without, library = true)
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_v1",
      (refused as PrototypeSpecValidation.Failure).error.message,
    )
  }

  @Test
  fun googleBackendStaysRefused() {
    val capabilities = protoViewerMcpAbout(42, "test").capabilities
    val google = mapSpec.replace("\"mapStyle\": \"streets\"", "\"mapStyle\": \"streets\", \"backend\": \"google\"")
    assertEquals(
      "Unsupported capabilities: prototype_platform_map_google_v1",
      (PrototypeSpecValidator.validate(google, capabilities, library = true)
          as PrototypeSpecValidation.Failure)
        .error
        .message,
    )
  }
}
