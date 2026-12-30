package dev.jasonpearson.automobile.protocol

import kotlin.test.assertEquals
import org.junit.jupiter.api.Test

/** The first error is the first by name, whether a field is unknown, missing or wrong. */
class PrototypeFieldOrderTest {
  private fun error(fields: String): Pair<String, String> {
    val spec =
      """{"id":"order","window":{"placement":{"type":"fullscreen"}},"root":{"type":"button"$fields}}"""
    val result = PrototypeSpecValidator.validate(spec) as PrototypeSpecValidation.Failure
    return result.error.path to result.error.message
  }

  @Test
  fun `an unknown field before a missing one is the error, and after it is not`() {
    val missing = "root.label" to "Required property"
    assertEquals(missing, error(""))
    assertEquals("root.aaa" to "Unknown property", error(""","zzz":1,"aaa":1"""))
    assertEquals(missing, error(""","zzz":1"""))
    assertEquals("root.zzz" to "Unknown property", error(""","label":"Go","zzz":1"""))
  }

  @Test
  fun `a wrong field before a missing one is the error, and after it is not`() {
    assertEquals("root.id", error(""","id":1""").first)
    assertEquals("root.label" to "Required property", error(""","testTag":1"""))
  }
}
