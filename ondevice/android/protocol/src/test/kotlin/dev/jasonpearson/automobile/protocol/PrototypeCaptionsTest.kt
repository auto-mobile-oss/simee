package dev.jasonpearson.automobile.protocol

import dev.jasonpearson.automobile.protocol.PrototypeCaptions.Cue
import java.io.File
import kotlinx.serialization.json.Json
import kotlinx.serialization.json.JsonArray
import kotlinx.serialization.json.contentOrNull
import kotlinx.serialization.json.jsonArray
import kotlinx.serialization.json.jsonObject
import kotlinx.serialization.json.jsonPrimitive
import kotlinx.serialization.json.long
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PrototypeCaptionsTest {
  @Test
  fun `the shared files give the same cues on every platform`() {
    val file =
      generateSequence(File(System.getProperty("user.dir") ?: ".").absoluteFile) { it.parentFile }
        .map { File(it, "test/fixtures/prototype-captions/webvtt.json") }
        .first { it.isFile }
    val cases = Json.parseToJsonElement(file.readText()).jsonArray.map { it.jsonObject }
    assertTrue(cases.size > 8)
    for (case in cases) {
      val name = case.getValue("name").jsonPrimitive.content
      val cues = PrototypeCaptions.webVtt(case.getValue("vtt").jsonPrimitive.content)
      val expected =
        (case.getValue("cues") as? JsonArray)?.map {
          val cue = it.jsonObject
          Cue(
            cue.getValue("startMs").jsonPrimitive.long,
            cue.getValue("endMs").jsonPrimitive.long,
            cue.getValue("text").jsonPrimitive.content,
          )
        }
      assertEquals(name, expected, cues)
      for (moment in case.getValue("at").jsonArray.map { it.jsonObject }) {
        val position = moment.getValue("positionMs").jsonPrimitive.long
        val text = moment.getValue("text").jsonPrimitive.contentOrNull
        assertEquals("$name at $position", text, PrototypeCaptions.shown(cues.orEmpty(), position))
      }
    }
  }

  @Test
  fun `a data array gives its cues, without the ones that can't be read`() {
    val data =
      """[{"startMs":0,"endMs":1500,"text":"Hello"},{"startMs":5,"endMs":5,"text":"Never"},
        {"startMs":1500,"endMs":3000},"Welcome",{"startMs":1500,"endMs":3000,"text":"<b>"}]"""
    assertEquals(
      listOf(Cue(0, 1500, "Hello"), Cue(1500, 3000, "<b>")),
      PrototypeCaptions.cues(Json.parseToJsonElement(data)),
    )
    assertNull(PrototypeCaptions.cues(Json.parseToJsonElement("{}")))
    assertNull(PrototypeCaptions.cues(null))
  }
}
