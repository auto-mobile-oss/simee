package dev.jasonpearson.automobile.protocol

import kotlinx.serialization.json.Json
import kotlinx.serialization.json.jsonPrimitive

/** Preserve duplicate members and bound nesting before kotlinx's recursive tree parser. */
internal object PrototypeStrictJson {
  fun prepare(input: String): String {
    val source = input.removePrefix("\uFEFF")
    Scanner(source).scan()
    return source
  }

  private class Scanner(val source: String) {
    private val stack = mutableListOf<MutableSet<String>?>()
    private var cursor = 0

    fun scan() {
      while (cursor < source.length) {
        when (val character = source[cursor++]) {
          '"' -> string()
          '{',
          '[' -> {
            stack.add(if (character == '{') mutableSetOf() else null)
            require(stack.size <= 128) { "JSON nesting limit exceeded" }
          }
          '}',
          ']' -> if (stack.isNotEmpty()) stack.removeAt(stack.lastIndex)
          else -> if (character == '-' || character in '0'..'9') number()
        }
      }
    }

    private fun string() {
      val start = cursor - 1
      stringEnd()
      require(cursor <= source.length) { "Invalid JSON" }
      val token = decoded(start, cursor)
      require(wellFormed(token)) { "Invalid Unicode JSON string" }
      var after = cursor
      while (after < source.length && source[after] in " \r\n\t") after++
      if (after < source.length && source[after] == ':') {
        require(stack.lastOrNull()?.add(token) != false) { "Duplicate JSON key" }
      }
    }

    /** Most strings are what they stand for: only one with an escape needs a parser of its own. */
    private fun decoded(start: Int, end: Int): String {
      val inside = start + 1 until end - 1
      val closed = end - start >= 2 && source[end - 1] == '"'
      return if (closed && inside.none { source[it] == '\\' || source[it] < ' ' }) {
        source.substring(start + 1, end - 1)
      } else {
        Json.parseToJsonElement(source.substring(start, end)).jsonPrimitive.content
      }
    }

    private fun stringEnd() {
      while (cursor < source.length) {
        when (source[cursor++]) {
          '\\' -> cursor++
          '"' -> return
        }
      }
    }

    private fun number() {
      val start = cursor - 1
      while (cursor < source.length && source[cursor] !in " \r\n\t,]}:") cursor++
      require(source.substring(start, cursor).toDoubleOrNull()?.isFinite() != false) {
        "Nonfinite JSON number"
      }
    }
  }

  private fun wellFormed(value: String): Boolean {
    var cursor = 0
    while (cursor < value.length) {
      val character = value[cursor++]
      if (character.isHighSurrogate()) {
        if (cursor == value.length || !value[cursor++].isLowSurrogate()) return false
      } else if (character.isLowSurrogate()) return false
    }
    return true
  }
}
