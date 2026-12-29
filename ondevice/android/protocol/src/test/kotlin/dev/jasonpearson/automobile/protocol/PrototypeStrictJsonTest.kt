package dev.jasonpearson.automobile.protocol

import kotlin.test.assertEquals
import kotlin.test.assertFailsWith
import org.junit.jupiter.api.Test

class PrototypeStrictJsonTest {
  @Test
  fun `the text comes back as it was, without a byte order mark`() {
    val text = """{"a":"plain","é":"héllo 👋","":"","b":"a\"b\\\u0041\n","c":[1,-2.5,"x"]}"""
    assertEquals(text, PrototypeStrictJson.prepare("\uFEFF$text"))
  }

  @Test
  fun `a key is a duplicate however it is written`() {
    val same =
      listOf(
        """{"a":1,"a":2}""",
        """{"a":1,"\u0061":2}""",
        """{"\u0061":1,"a" :2}""",
        """{"\/":1,"/":2}""",
        """{"":1,"":2}""",
      )
    for (text in same) {
      val error =
        assertFailsWith<IllegalArgumentException>(text) { PrototypeStrictJson.prepare(text) }
      assertEquals("Duplicate JSON key", error.message, text)
    }
    PrototypeStrictJson.prepare("""{"a":{"a":"a"},"A":"a","\\u0061":["a","a"]}""")
  }

  @Test
  fun `half a surrogate pair is refused, escaped or not`() {
    for (text in
      listOf("\"\uD83D\"", "\"\uDC4B\"", "\"\uDC4B\uD83D\"", """"\ud83d"""", """"\udc4b x"""")) {
      val error = assertFailsWith<IllegalArgumentException> { PrototypeStrictJson.prepare(text) }
      assertEquals("Invalid Unicode JSON string", error.message)
    }
    PrototypeStrictJson.prepare(""""\ud83d\udc4b 👋"""")
  }

  @Test
  fun `a string that isn't valid JSON is refused`() {
    for (text in
      listOf(""""\x"""", """"\u12"""", """"\u12G4"""", "\"", "\"abc", "\"abc\\", "{\"a\":\"")) {
      assertFailsWith<IllegalArgumentException>(text) { PrototypeStrictJson.prepare(text) }
    }
  }
}
