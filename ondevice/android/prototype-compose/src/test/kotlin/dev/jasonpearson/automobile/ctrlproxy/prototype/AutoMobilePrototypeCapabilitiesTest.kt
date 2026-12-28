package dev.jasonpearson.automobile.ctrlproxy.prototype

import dev.jasonpearson.automobile.protocol.PrototypeCapabilityLists
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidation
import dev.jasonpearson.automobile.protocol.PrototypeSpecValidator
import dev.jasonpearson.automobile.prototype.AutoMobilePrototype
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class AutoMobilePrototypeCapabilitiesTest {
  @Test
  fun `production getter delegates to the sdk gated capabilities set`() {
    assertEquals(
      AutoMobilePrototype.capabilitiesForSdk(android.os.Build.VERSION.SDK_INT),
      AutoMobilePrototype.capabilities,
    )
    assertTrue("prototype_custom_shaders_v1" !in AutoMobilePrototype.capabilitiesForSdk(32))
    assertTrue("prototype_custom_shaders_v1" in AutoMobilePrototype.capabilitiesForSdk(33))
  }

  @Test
  fun `embedded renderer supports fullscreen window chrome on every sdk`() {
    assertTrue("prototype_window_chrome_v1" in AutoMobilePrototype.capabilitiesForSdk(32))
    assertTrue("prototype_window_chrome_v1" in AutoMobilePrototype.capabilitiesForSdk(33))
    assertTrue("prototype_window_chrome_v1" in AutoMobilePrototype.capabilities)
  }

  @Test
  fun `remote images are accepted by the advertised renderer on every sdk`() {
    val spec =
      """{"id":"remote","window":{"placement":{"type":"fullscreen"}},"root":{"type":"image","url":"https://example.com/a"}}"""
    for (sdk in listOf(32, 33, 36)) {
      val capabilities = AutoMobilePrototype.capabilitiesForSdk(sdk)
      assertTrue("prototype_remote_image_v1" in capabilities)
      assertTrue(
        PrototypeSpecValidator.validate(spec, supportedCapabilities = capabilities)
          is PrototypeSpecValidation.Success,
      )
      assertTrue(
        PrototypeSpecValidator.validate(
          spec,
          supportedCapabilities = capabilities - "prototype_remote_image_v1",
        ) is PrototypeSpecValidation.Failure,
      )
    }
  }

  @Test
  fun `glass is advertised for both the tonal scrim and blur`() {
    assertTrue("prototype_glass_v1" in AutoMobilePrototype.capabilitiesForSdk(30))
    assertTrue("prototype_glass_v1" in AutoMobilePrototype.capabilitiesForSdk(33))
  }

  @Test
  fun `the overlay and the embedded renderer accept a scroll edge effect`() {
    val spec =
      """{"id":"edge","window":{"placement":{"type":"fullscreen"}},"root":{"type":"scroll","edgeEffect":"soft","child":{"type":"spacer"}}}"""
    val renderers =
      listOf(
        AutoMobilePrototype.capabilitiesForSdk(30),
        PrototypeCapabilityLists.CTRLPROXY.toSet(),
      )
    for (capabilities in renderers) {
      assertTrue(
        PrototypeSpecValidator.validate(spec, supportedCapabilities = capabilities)
          is PrototypeSpecValidation.Success,
      )
    }
  }

  @Test
  fun `secure storage is advertised only by a registered host module`() {
    val module = PrototypeSecureStorageModule(MemorySecureStore())
    val platform = dev.jasonpearson.automobile.prototype.PrototypePlatform(listOf(module))
    assertTrue(
      PrototypeSecureStorageModule.CAPABILITY in AutoMobilePrototype.capabilities(platform),
    )
    assertTrue(PrototypeSecureStorageModule.CAPABILITY !in AutoMobilePrototype.capabilities)
    module.close()
  }

  @Test
  fun `capabilities are sorted`() {
    val capabilities = AutoMobilePrototype.capabilities.toList()
    assertEquals(capabilities.sorted(), capabilities)
  }
}
