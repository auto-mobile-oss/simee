package dev.jasonpearson.automobile.protocol

import java.io.File
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import org.junit.jupiter.api.Assertions.assertEquals
import org.junit.jupiter.api.BeforeAll
import org.junit.jupiter.api.DynamicTest
import org.junit.jupiter.api.Test
import org.junit.jupiter.api.TestFactory

class PrototypeContractPatternsTest {
  companion object {
    @BeforeAll
    @JvmStatic
    fun loadContract() {
      check(PrototypeSpecContract.patterns.isNotEmpty())
    }
  }

  private val fixtures =
    Json.parseToJsonElement(File(fixtureDirectory(), "patterns.json").readText()).jsonObject

  @Test
  fun `corpus covers every contract pattern`() {
    assertEquals(PrototypeSpecContract.patterns.keys, fixtures.keys)
  }

  @Test
  fun `a path key is checked by hand as the contract's pattern does`() {
    val pattern = PrototypeSpecContract.pathKeyPattern
    // Every ASCII and Latin-1 character, and digits and letters beyond them, first and later.
    val others = listOf('\u0130', '\u017F', '\u0660', '\u212A', '\uFF21', '\uD835')
    for (character in ('\u0000'..'\u00FF') + others) {
      for (key in listOf("$character", "a$character", "${character}a", "a${character}a")) {
        val at = "U+%04X in ${key.length}".format(character.code)
        assertEquals(pattern.matches(key), PrototypeValidationPaths.isPathKey(key), at)
      }
    }
    assertEquals("a.b", PrototypeValidationPaths.keyPath("a", "b"))
    assertEquals("$[\"b-c\"]", PrototypeValidationPaths.keyPath("", "b-c"))
  }

  @TestFactory
  fun patternVerdicts(): List<DynamicTest> = fixtures.flatMap { (name, cases) ->
    cases.jsonObject.flatMap { (verdict, values) ->
      values.jsonArray.map { value ->
        DynamicTest.dynamicTest("$name $verdict $value") {
          val text = value.jsonPrimitive.content
          val accepted = verdict == "accepted"
          assertEquals(accepted, PrototypeSpecContract.patterns.getValue(name).matches(text))
          when (name) {
            "pathKey" -> assertEquals(accepted, PrototypeValidationPaths.isPathKey(text))
            "stateKey" -> assertEquals(accepted, PrototypeRepeatTemplate.isFieldName(text))
            "boundKey" -> assertEquals(accepted, PrototypeRepeatTemplate.isBoundKey(text))
            "pointer" -> assertEquals(accepted, PrototypeDataPointer.isValid(text))
          }
        }
      }
    }
  }
}
